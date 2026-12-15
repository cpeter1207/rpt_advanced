//! Ciphertext, separate delivered key IDs, exact retry and publication faults.
use super::*;
use crate::configuration_transaction::maintenance::{
    Maintenance, MaintenanceError, serialize_receipt_fixture,
};

#[test]
fn maintenance_descriptor_inspects_the_store_and_releases_borrowed_output() {
    use crate::abi;
    use rpt_advanced_core::config::resources::manifest::ContentHash;
    use std::ffi::{c_char, c_void};

    unsafe extern "C" {
        fn rptadv_product_store_maintenance_descriptor_v1()
        -> *const abi::rptadv_store_maintenance_v1;
    }
    unsafe extern "C" fn copy(context: *mut c_void, bytes: *const c_char, length: usize) {
        // The caller lends its output buffer and the descriptor lends one readable span.
        let output = unsafe { &mut *context.cast::<Vec<u8>>() };
        output.extend_from_slice(unsafe { std::slice::from_raw_parts(bytes.cast(), length) });
    }

    // The public getter returns an immutable table while the linked Product is loaded.
    let descriptor = unsafe { rptadv_product_store_maintenance_descriptor_v1().as_ref() }.unwrap();
    assert_eq!(
        descriptor.struct_size as usize,
        size_of::<abi::rptadv_store_maintenance_v1>()
    );
    assert_eq!(descriptor.abi_version, 1);
    assert_eq!(&descriptor.capability, b"rptadv.store1\0\0\0");
    let run = descriptor.run.unwrap();

    const INSPECT: u32 = 1;
    let (fixture, owner) = Fixture::new();
    let request = serde_json::to_vec(&json!({"store_root":&fixture.0,"store_uuid":STORE})).unwrap();
    let call = |operation, request: &[u8]| {
        let mut bytes = Vec::<u8>::new();
        let status = unsafe {
            run(
                operation,
                request.as_ptr().cast(),
                request.len(),
                Some(copy),
                (&mut bytes as *mut Vec<u8>).cast(),
            )
        };
        (status, rptadv_json::decode_value(&bytes).unwrap())
    };
    let inspect = || {
        let (status, value) = call(INSPECT, &request);
        assert_eq!(status, 0);
        value
    };
    let unselected = inspect();
    assert_eq!(unselected["status"], "unselected");
    assert_eq!(unselected["maintenance"]["status"], "none");
    assert!(unselected.get("state_sha256").is_none());
    let state = {
        let guard = owner.try_edit().unwrap();
        assert!(guard.read_state(LIMITS.max_file_bytes).unwrap().is_none());
        first(&Transaction::new(&guard, LIMITS));
        guard.read_state(LIMITS.max_file_bytes).unwrap().unwrap()
    };
    let selected = inspect();
    assert_eq!(selected["status"], "complete");
    assert_eq!(selected["maintenance"]["status"], "none");
    assert_eq!(selected["required_key_ids"], json!([]));
    assert_eq!(selected["desired_revision"], "first");
    assert_eq!(selected["last_known_good_revision"], "first");
    let state_sha256: ContentHash = selected["state_sha256"].as_str().unwrap().parse().unwrap();
    assert_eq!(state_sha256, hash(&state));
    let _: ContentHash = selected["working_sha256"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let absent_key = rptadv_peer_support::working_files::transaction::new_identity()
        .unwrap()
        .to_string();
    for (store, error) in [(SITE, "wrong_store"), (STORE, "secrets_unavailable")] {
        let verification = serde_json::to_vec(&json!({
            "store_root": &fixture.0, "store_uuid": store, "write_key_id": absent_key,
        }))
        .unwrap();
        assert_eq!(
            call(8, &verification),
            (-1, json!({"status":"failed", "error":error})),
        );
    }

    // The same descriptor also supports a caller that only needs the result code.
    let status = unsafe {
        run(
            INSPECT,
            request.as_ptr().cast(),
            request.len(),
            None,
            std::ptr::null_mut(),
        )
    };
    assert_eq!(status, 0);
    drop(owner);
    let selector = fixture.0.join("state.json");
    let held = fixture.0.join("held-selector");
    fs::rename(&selector, &held).unwrap();
    assert_eq!(
        call(INSPECT, &request),
        (-1, json!({"status":"failed", "error":"invalid_graph"}))
    );
    assert!(!selector.exists());
    fs::rename(held, &selector).unwrap();
    let gc = serde_json::to_vec(&json!({
        "store_root": &fixture.0, "store_uuid": STORE, "expected_state_sha256": selected["state_sha256"]
    })).unwrap();
    let metadata = "working/site/metadata.json";
    let original = fs::read(fixture.0.join(metadata)).unwrap();
    let edited = prepared("offline-edit").1;
    fixture.put(metadata, &edited);
    let (source, _source_owner) = fix1_public("restore-source");
    let request = json!({
        "store_root": &fixture.0, "store_uuid": STORE,
        "expected_state_sha256": selected["state_sha256"], "write_key_id": "example"
    });
    let mut restore = request.clone();
    restore["other_root"] = json!(&source.0);
    restore["working_sha256"] = selected["working_sha256"].clone();
    let mut rotate = request;
    rotate["new_key_id"] = json!("alternate");

    // A hand edit after inspection must survive every operation that relies on that baseline.
    for (operation, request) in [
        (2, gc.clone()),
        (4, serde_json::to_vec(&restore).unwrap()),
        (5, serde_json::to_vec(&rotate).unwrap()),
    ] {
        assert_eq!(
            call(operation, &request),
            (-1, json!({"status":"failed", "error":"external_edit"})),
            "operation {operation}"
        );
        assert_eq!(fs::read(fixture.0.join(metadata)).unwrap(), edited);
        assert_eq!(fs::read(&selector).unwrap(), state);
        assert_eq!(inspect()["maintenance"]["status"], "none");
    }
    fixture.put(metadata, &original);
    let (status, completed) = call(2, &gc);
    assert_eq!(status, 0);
    assert_eq!(call(2, &gc), (0, completed));
    assert_eq!(inspect()["maintenance"]["status"], "completed");
    assert_eq!(fs::read(selector).unwrap(), state);
}

#[test]
fn verifies_staged_restore_without_taking_the_writer_lease() {
    use crate::configuration_transaction::maintenance::execute_test_request;

    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "verifies_staged_restore_without_taking_the_writer_lease"
    )) {
        return;
    }
    let (source, store) = fix1_private();
    let selector = source.0.join("state.json");
    let original = fs::read(&selector).unwrap();
    let mut request = json!({"store_root":source.0,"store_uuid":STORE,"write_key_id":"example"});
    let verify = |request: &Value| execute_test_request(8, request, None);

    assert_eq!(store.try_writer_lease().unwrap_err(), CaptureError::Busy);
    let verified = verify(&request).unwrap();
    assert_eq!(verified["desired_revision"], "first");
    assert_eq!(verified["last_known_good_revision"], "first");
    assert_eq!(verified["required_key_ids"], json!(["example"]));
    request["write_key_id"] = json!("alternate");
    assert_eq!(verify(&request), Err(MaintenanceError::SecretsUnavailable));
    request["write_key_id"] = json!("example");

    let guard = store.try_edit().unwrap();
    assert_eq!(verify(&request), Err(MaintenanceError::Conflict));
    drop(guard);
    request["write_key_id"] = json!("absent");
    assert_eq!(verify(&request), Err(MaintenanceError::SecretsUnavailable));
    request["write_key_id"] = json!("not/a/key");
    assert_eq!(verify(&request), Err(MaintenanceError::InvalidGraph));
    request.as_object_mut().unwrap().remove("write_key_id");
    assert_eq!(verify(&request), Err(MaintenanceError::InvalidGraph));
    request["write_key_id"] = json!("example");
    request["store_uuid"] = json!(SITE);
    assert_eq!(verify(&request), Err(MaintenanceError::WrongStore));

    request["store_uuid"] = json!(STORE);
    let nonexistent = source.0.join("absent");
    request["store_root"] = json!(nonexistent);
    assert_eq!(verify(&request), Err(MaintenanceError::InvalidGraph));
    assert!(!nonexistent.exists());
    request["store_root"] = json!(source.0);

    let held_selector = source.0.join("held-selector");
    fs::rename(&selector, &held_selector).unwrap();
    assert_eq!(verify(&request), Err(MaintenanceError::InvalidGraph));
    assert!(!selector.exists());
    fs::rename(held_selector, &selector).unwrap();

    let keys = PathBuf::from(std::env::var_os("CREDENTIALS_DIRECTORY").unwrap());
    fs::set_permissions(&keys, fs::Permissions::from_mode(0o700)).unwrap();
    let credentials = keys.join("rpt-advanced.aead.example");
    fs::rename(&credentials, keys.join("withheld")).unwrap();
    fs::set_permissions(&keys, fs::Permissions::from_mode(0o500)).unwrap();
    assert_eq!(verify(&request), Err(MaintenanceError::SecretsUnavailable));
    assert_eq!(fs::read(selector).unwrap(), original);
    assert!(!source.0.join("maintenance.json").exists());
}

const TEST: &str = "configuration_transaction::tests::private::maintenance::retained_rotation_and_backup_use_real_keys_and_atomic_selectors";
#[test]
fn retained_rotation_and_backup_use_real_keys_and_atomic_selectors() {
    if std::env::var_os("TASK43_KEYS")
        .is_none_or(|dir| std::env::var_os("CREDENTIALS_DIRECTORY") != Some(dir))
    {
        let (f, _) = Fixture::new();
        for (id, value) in [("example", 9), ("alternate", 3)] {
            f.put(&format!("keys/rpt-advanced.aead.{id}"), &[value; 32]);
            fs::set_permissions(
                f.0.join(format!("keys/rpt-advanced.aead.{id}")),
                fs::Permissions::from_mode(0o400),
            )
            .unwrap();
        }
        let dir = f.0.join("keys");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env("TASK43_KEYS", &dir)
            .env("CREDENTIALS_DIRECTORY", &dir)
            .status()
            .unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.success());
        return;
    }
    let old = KeyId::new("example").unwrap();
    let new = KeyId::new("alternate").unwrap();
    let missing = KeyId::new("missing").unwrap();
    {
        let (_fixture, store) = Fixture::new();
        let guard = store.try_edit().unwrap();
        first(&Transaction::new(&guard, LIMITS));
        let proof = store.provisioning_writer_lease().unwrap();
        let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
        let before = maintenance.capture().unwrap();
        let bytes = guard.read_state(10000).unwrap();
        assert_eq!(
            maintenance.retain(proof, before.digest(), &[], &missing),
            Err(MaintenanceError::SecretsUnavailable)
        );
        assert_eq!(guard.read_state(10000).unwrap(), bytes);
        maintenance
            .retain(proof, before.digest(), &[], &old)
            .unwrap();
    }
    for pending in [false, true] {
        for boundary in [
            None,
            Some(Boundary::PrivateArtifacts),
            Some(Boundary::Manifest),
            Some(Boundary::Pointer),
            Some(Boundary::FinalSync),
        ] {
            let (f, store) = Fixture::new();
            {
                let g = store.try_edit().unwrap();
                let tx = Transaction::new(&g, LIMITS).with_write_key(&old);
                commit_account(
                    &tx,
                    "first",
                    Some((INSTANCE, 123)),
                    &[write(
                        Some(json!(ACCOUNT_SECRET)),
                        INSTANCE.parse().unwrap(),
                        CredentialSlot::AllStarLink,
                    )],
                )
                .unwrap();
                if !pending {
                    activate(&tx);
                }
            }
            drop(store);
            let store = WorkingFiles::open(&f.0).unwrap();
            let lease = store.try_writer_lease().unwrap();
            let g = store.try_edit().unwrap();
            let m = Maintenance::new(&g, STORE.parse().unwrap(), LIMITS);
            if pending {
                let interrupted = m.capture().unwrap();
                assert_eq!(m.plan_gc(&lease).unwrap().paths().count(), 0);
                assert_eq!(
                    m.prepare_rotation(&lease, &old, &new).err(),
                    Some(MaintenanceError::Conflict)
                );
                assert_eq!(m.capture().unwrap().digest(), interrupted.digest());
                for (path, bytes) in interrupted.artifacts() {
                    assert_eq!(fs::read(f.0.join(path)).unwrap(), bytes);
                }
                Transaction::new(&g, LIMITS)
                    .with_write_key(&old)
                    .reconcile()
                    .unwrap();
            }
            let before = m.capture().unwrap();
            let before_hash = before.digest();
            let raw_state = g.read_state(10000).unwrap();
            assert_eq!(
                m.retain(
                    &lease,
                    before_hash,
                    &before.state().retained_recovery,
                    &missing
                ),
                Err(MaintenanceError::SecretsUnavailable)
            );
            assert_eq!(
                m.retain(&lease, before_hash, &before.state().retained_recovery, &new),
                Err(MaintenanceError::SecretsUnavailable)
            );
            assert_eq!(g.read_state(10000).unwrap(), raw_state);
            m.retain(&lease, before_hash, &before.state().retained_recovery, &old)
                .unwrap();

            assert_eq!(
                m.prepare_rotation(&lease, &new, &old).err(),
                Some(MaintenanceError::SecretsUnavailable)
            );
            assert_eq!(
                m.prepare_rotation(&lease, &old, &missing).err(),
                Some(MaintenanceError::SecretsUnavailable)
            );
            assert_eq!(m.capture().unwrap().digest(), before_hash);
            let plan = m.prepare_rotation(&lease, &old, &new).unwrap();
            if !pending && boundary.is_none() {
                let working_path = f.0.join("working/site/metadata.json");
                let working_bytes = fs::read(&working_path).unwrap();
                fs::write(&working_path, b"unresolved external edit").unwrap();
                assert_eq!(
                    m.prepare_rotation(&lease, &old, &new).err(),
                    Some(MaintenanceError::ExternalEdit)
                );
                assert_eq!(m.rotate(&lease, &plan), Err(MaintenanceError::ExternalEdit));
                assert_eq!(hash(&g.read_state(10000).unwrap().unwrap()), before_hash);
                fs::write(&working_path, working_bytes).unwrap();
                let path =
                    std::path::PathBuf::from(std::env::var_os("CREDENTIALS_DIRECTORY").unwrap())
                        .join("rpt-advanced.aead.example");
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                fs::write(&path, [4; 32]).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
                assert_eq!(
                    m.rotate(&lease, &plan),
                    Err(MaintenanceError::SecretsUnavailable)
                );
                assert_eq!(hash(&g.read_state(10000).unwrap().unwrap()), before_hash);
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                fs::write(&path, [9; 32]).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
                let path = path.with_file_name("rpt-advanced.aead.alternate");
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                fs::write(&path, [8; 32]).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
                assert_eq!(
                    m.rotate(&lease, &plan),
                    Err(MaintenanceError::SecretsUnavailable)
                );
                assert_eq!(hash(&g.read_state(10000).unwrap().unwrap()), before_hash);
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                fs::write(&path, [3; 32]).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
            }

            if let Some(point) = boundary {
                let fault = |at| {
                    if at == point {
                        Err(TransactionError::StorageFault)
                    } else {
                        Ok(())
                    }
                };
                assert!(
                    Maintenance::new(&g, STORE.parse().unwrap(), LIMITS)
                        .with_checkpoint(&fault)
                        .rotate(&lease, &plan)
                        .is_err()
                );
                let actual = hash(&g.read_state(10000).unwrap().unwrap());
                if matches!(point, Boundary::FinalSync | Boundary::Pointer) {
                    assert_ne!(actual, before_hash);
                } else {
                    assert_eq!(actual, before_hash);
                }
                for (path, bytes) in before.artifacts() {
                    assert_eq!(fs::read(f.0.join(path)).unwrap(), bytes);
                }
            }
            m.rotate(&lease, &plan).unwrap();
            let after = m.capture().unwrap();
            assert_eq!(
                after.state().desired.revision,
                before.state().desired.revision
            );
            assert_ne!(after.state().desired, before.state().desired);
            assert_eq!(after.state().activation, before.state().activation);
            assert!(after.state().journal.is_none());
            assert!(
                after
                    .state()
                    .retained_recovery
                    .contains(&before.state().desired)
            );
            assert!(
                after
                    .required_keys()
                    .iter()
                    .any(|k| k.as_str() == "example")
            );
            assert!(
                after
                    .required_keys()
                    .iter()
                    .any(|k| k.as_str() == "alternate")
            );
            let count = after.artifacts().count();
            m.rotate(&lease, &plan).unwrap();
            assert_eq!(m.capture().unwrap().artifacts().count(), count);
            let tx = Transaction::new(&g, LIMITS).with_write_key(&new);
            let selected = tx.inspect().unwrap();
            assert_eq!(
                selected
                    .private
                    .credentials()
                    .unwrap()
                    .get(INSTANCE.parse().unwrap(), CredentialSlot::AllStarLink)
                    .unwrap()
                    .expose_bytes(),
                ACCOUNT_SECRET.as_bytes()
            );
            if pending {
                tx.reconcile().unwrap();
            }
            for (path, bytes) in before.artifacts() {
                assert_eq!(fs::read(f.0.join(path)).unwrap(), bytes);
            }
            let (backup, bstore) = Fixture::new();
            let bg = bstore.try_edit().unwrap();
            let proof = bstore.provisioning_writer_lease().unwrap();
            after.write_to(&bg, proof).unwrap();
            let restored = Maintenance::new(&bg, STORE.parse().unwrap(), LIMITS)
                .capture()
                .unwrap();
            for (path, bytes) in after.artifacts() {
                assert_eq!(fs::read(backup.0.join(path)).unwrap(), bytes);
                assert!(restored.artifacts().any(|(p, b)| p == path && b == bytes));
                assert!(!String::from_utf8_lossy(bytes).contains(ACCOUNT_SECRET));
            }
            assert!(!backup.0.join("keys").exists());
            assert_eq!(restored.state(), after.state());
            if !pending && boundary.is_none() {
                let (target, tstore) = Fixture::new();
                let tg = tstore.try_edit().unwrap();
                let proof = tstore.provisioning_writer_lease().unwrap();
                let tm = Maintenance::new(&tg, STORE.parse().unwrap(), LIMITS);
                let restore = tm
                    .prepare_restore(
                        proof,
                        m.capture().unwrap(),
                        None,
                        digest(&Transaction::new(&tg, LIMITS).inventory().unwrap()),
                        &new,
                    )
                    .unwrap();
                let fail = |point| {
                    if point == Boundary::Working {
                        Err(TransactionError::StorageFault)
                    } else {
                        Ok(())
                    }
                };
                assert!(
                    Maintenance::new(&tg, STORE.parse().unwrap(), LIMITS)
                        .with_checkpoint(&fail)
                        .restore(proof, &restore)
                        .is_err()
                );
                let selected = tm.restore(proof, &restore).unwrap();
                assert_eq!(selected.activation, Activation::Pending);
                assert!(selected.journal.is_none());
                assert_ne!(selected.desired.revision, after.state().desired.revision);
                assert!(selected.retained_recovery.contains(&after.state().desired));
                tm.restore(proof, &restore).unwrap();
                let tx = Transaction::new(&tg, LIMITS).with_write_key(&new);
                assert_eq!(
                    tx.inspect()
                        .unwrap()
                        .private
                        .credentials()
                        .unwrap()
                        .get(INSTANCE.parse().unwrap(), CredentialSlot::AllStarLink)
                        .unwrap()
                        .expose_bytes(),
                    ACCOUNT_SECRET.as_bytes()
                );
                assert!(!target.0.join("keys").exists());
                let dir =
                    std::path::PathBuf::from(std::env::var_os("CREDENTIALS_DIRECTORY").unwrap());
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
                fs::rename(
                    dir.join("rpt-advanced.aead.example"),
                    dir.join("held-example"),
                )
                .unwrap();
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
                assert_eq!(
                    Transaction::new(&g, LIMITS)
                        .with_write_key(&new)
                        .inspect()
                        .unwrap()
                        .private
                        .state(),
                    SecretsState::Ready
                );
                assert_eq!(
                    m.capture().err(),
                    Some(MaintenanceError::SecretsUnavailable)
                );
                let tx = Transaction::new(&g, LIMITS).with_write_key(&new);
                let retained = tx.inspect().unwrap().state.retained_recovery;
                commit_account(&tx, "without-old-key", Some((INSTANCE, 123)), &[]).unwrap();
                activate(&tx);
                assert_eq!(tx.inspect().unwrap().state.retained_recovery, retained);
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
                fs::rename(
                    dir.join("held-example"),
                    dir.join("rpt-advanced.aead.example"),
                )
                .unwrap();
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
            }
        }
    }
}

pub(crate) fn fix1_keys(test: &str) -> bool {
    if std::env::var_os("TASK43_FIX1_KEYS")
        .is_some_and(|dir| std::env::var_os("CREDENTIALS_DIRECTORY") == Some(dir))
    {
        return false;
    }
    let (f, _) = Fixture::new();
    for (id, byte) in [("example", 9), ("alternate", 3)] {
        f.put(&format!("keys/rpt-advanced.aead.{id}"), &[byte; 32]);
        fs::set_permissions(
            f.0.join(format!("keys/rpt-advanced.aead.{id}")),
            fs::Permissions::from_mode(0o400),
        )
        .unwrap();
    }
    let dir = f.0.join("keys");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env("TASK43_FIX1_KEYS", &dir)
        .env("CREDENTIALS_DIRECTORY", &dir)
        .status()
        .unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(result.success(), "fix1 credential child failed: {test}");
    true
}

fn fix1_public(revision: &str) -> (Fixture, WorkingFiles) {
    let (fixture, store) = Fixture::new();
    {
        let guard = store.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        let (manifest, bytes) = prepared(revision);
        tx.commit(
            Admission::Provision {
                store: STORE.parse().unwrap(),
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
        activate(&tx);
    }
    (fixture, store)
}
fn fix1_capture(store: &WorkingFiles) -> crate::configuration_transaction::maintenance::Backup {
    let guard = store.try_edit().unwrap();
    Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS)
        .capture()
        .unwrap()
}
fn fix1_size(backup: &crate::configuration_transaction::maintenance::Backup) -> u64 {
    backup.state().encode().unwrap().len() as u64
        + backup
            .artifacts()
            .map(|(_, bytes)| bytes.len() as u64)
            .sum::<u64>()
}
fn fix1_private() -> (Fixture, WorkingFiles) {
    let (fixture, store) = Fixture::new();
    {
        let guard = store.try_edit().unwrap();
        let key = KeyId::new("example").unwrap();
        let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
        commit_account(
            &tx,
            "first",
            Some((INSTANCE, 123)),
            &[write(
                Some(json!(ACCOUNT_SECRET)),
                INSTANCE.parse().unwrap(),
                CredentialSlot::AllStarLink,
            )],
        )
        .unwrap();
        activate(&tx);
    }
    (fixture, store)
}

pub(in crate::configuration_transaction) fn with_private_transaction(
    test: impl FnOnce(&EditGuard<'_>, ResourceId, CaptureLimits),
) {
    let (_fixture, files) = fix1_private();
    let guard = files.try_edit().unwrap();
    test(&guard, STORE.parse().unwrap(), LIMITS);
}

#[cfg(target_os = "linux")]
fn refuse_getrandom_on_test_thread() {
    let instruction = |code: u32, k| libc::sock_filter {
        code: code as u16,
        jt: 0,
        jf: 0,
        k,
    };
    let mut filter = [
        instruction(
            libc::BPF_LD | libc::BPF_W | libc::BPF_ABS,
            std::mem::offset_of!(libc::seccomp_data, nr) as u32,
        ),
        libc::sock_filter {
            jf: 1,
            ..instruction(
                libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
                libc::SYS_getrandom as u32,
            )
        },
        instruction(
            libc::BPF_RET | libc::BPF_K,
            libc::SECCOMP_RET_ERRNO | libc::EIO as u32,
        ),
        instruction(libc::BPF_RET | libc::BPF_K, libc::SECCOMP_RET_ALLOW),
    ];
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    let zero: libc::c_ulong = 0;
    // SAFETY: the scalars have the prctl variadic widths. The kernel copies the
    // valid filter and applies it only to this dedicated test thread.
    unsafe {
        assert_eq!(
            libc::prctl(
                libc::PR_SET_NO_NEW_PRIVS,
                1 as libc::c_ulong,
                zero,
                zero,
                zero
            ),
            0,
            "prepare getrandom fault filter: {}",
            std::io::Error::last_os_error()
        );
        assert_eq!(
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::c_ulong::from(libc::SECCOMP_MODE_FILTER),
                std::ptr::addr_of!(program),
                zero,
                zero,
            ),
            0,
            "install getrandom fault filter: {}",
            std::io::Error::last_os_error()
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn private_sealing_refuses_unavailable_entropy_without_publishing() {
    use crate::configuration_private::PrivateStore;

    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "private_sealing_refuses_unavailable_entropy_without_publishing"
    )) {
        return;
    }
    let (_fixture, files) = fix1_private();
    let guard = files.try_edit().unwrap();
    let store = STORE.parse().unwrap();
    let key = KeyId::new("example").unwrap();
    let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
    let selected = tx.inspect().unwrap();
    let owners = selected
        .desired
        .assemble_candidate()
        .unwrap()
        .credential_owners()
        .unwrap();
    let prior = selected.private.credentials().unwrap();
    let resource = INSTANCE.parse().unwrap();
    let slot = CredentialSlot::AllStarLink;
    assert!(prior.retain(resource, slot).is_some());
    let edits = [write(Some(json!("replacement fixture")), resource, slot)];
    let private = PrivateStore {
        guard: &guard,
        store,
        limits: LIMITS,
        write_key: Some(&key),
    };
    let maintenance = Maintenance::new(&guard, store, LIMITS);
    let before = maintenance.capture().unwrap();
    let inventory = guard.discover_artifacts(LIMITS).unwrap();

    let result = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                // Replacing an existing credential retains its record ID and
                // reaches fresh sealed-version/nonce generation directly.
                refuse_getrandom_on_test_thread();
                private.prepare(prior, &owners, &edits)
            })
            .join()
            .unwrap()
    });
    assert_eq!(result, Err(TransactionError::StorageFault));

    let after = maintenance.capture().unwrap();
    assert_eq!(after.digest(), before.digest());
    assert_eq!(after.state(), before.state());
    assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), inventory);
    assert!(after.artifacts().eq(before.artifacts()));
}

#[test]
fn inspect_checks_private_key_for_the_last_known_good_revision() {
    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "inspect_checks_private_key_for_the_last_known_good_revision"
    )) {
        return;
    }
    let (_fixture, store) = fix1_private();
    let guard = store.try_edit().unwrap();
    let key = KeyId::new("example").unwrap();
    let alternate = KeyId::new("alternate").unwrap();
    let original = Transaction::new(&guard, LIMITS).with_write_key(&key);
    commit_account(&original, "public-only", None, &[]).unwrap();
    original.reconcile().unwrap();

    let before = original.inspect().unwrap();
    assert_eq!(before.status, StartupStatus::Interrupted);
    assert!(before.desired.manifest().private().is_none());
    let retained = before.last_known_good.as_ref().unwrap();
    assert!(retained.manifest().private().is_some());

    let selected = Transaction::new(&guard, LIMITS)
        .with_write_key(&alternate)
        .inspect()
        .unwrap();
    assert_eq!(selected.private.state(), SecretsState::Ready);
    assert_eq!(
        selected.last_known_good_private.unwrap().state(),
        SecretsState::Locked
    );
    assert_eq!(selected.status, StartupStatus::SecretsUnavailable);
    assert_eq!(selected.digest, before.digest);
    assert_eq!(original.inspect().unwrap().status, before.status);
}

#[test]
fn fix1_fresh_gc_requires_durable_forgotten_selector_before_unlink() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix1_fresh_gc_requires_durable_forgotten_selector_before_unlink",
    ) {
        return;
    }
    let (f, store) = fix1_public("first");
    let key = KeyId::new("example").unwrap();
    let protected;
    let before_forget;
    {
        let guard = store.try_edit().unwrap();
        let proof = store.provisioning_writer_lease().unwrap();
        let old =
            crate::configuration_transaction::tests::maintenance::fix1_orphan(&guard, "history");
        let m = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
        m.retain(proof, m.capture().unwrap().digest(), &[old], &key)
            .unwrap();
        let selected = m.capture().unwrap();
        before_forget = selected.digest();
        protected = selected
            .artifacts()
            .map(|(p, b)| (p.to_owned(), b.to_vec()))
            .collect::<Vec<_>>();
        let fail = |point| {
            if point == Boundary::FinalSync {
                Err(TransactionError::StorageFault)
            } else {
                Ok(())
            }
        };
        assert_eq!(
            Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS)
                .with_checkpoint(&fail)
                .retain(proof, selected.digest(), &[], &key),
            Err(MaintenanceError::DurabilityUnknown)
        );
        assert!(m.capture().unwrap().state().retained_recovery.is_empty());
    }
    drop(store);
    let store = WorkingFiles::open(&f.0).unwrap();
    let proof = store.try_writer_lease().unwrap();
    let guard = store.try_edit().unwrap();
    let m = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let reserved = m.plan_gc(&proof).unwrap();
    assert_eq!(
        m.collect(&proof, &reserved),
        Err(MaintenanceError::Conflict)
    );
    m.retain(&proof, before_forget, &[], &key).unwrap();
    let plan = m.plan_gc(&proof).unwrap();
    assert!(plan.paths().any(|p| p == "manifests/history.json"));
    let fail = |point| {
        if point == Boundary::PointerBarrier {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS)
            .with_checkpoint(&fail)
            .collect(&proof, &plan),
        Err(MaintenanceError::DurabilityUnknown),
        "GC unlinked before confirming durability of the visible selector"
    );
    for (path, bytes) in protected {
        assert_eq!(fs::read(f.0.join(path)).unwrap(), bytes);
    }
}

#[test]
fn fix1_unknown_authenticated_index_refuses_lossy_rotation() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix1_unknown_authenticated_index_refuses_lossy_rotation",
    ) {
        return;
    }
    use rpt_advanced_core::config::resources::manifest::PrivateReference;
    use rptadv_peer_support::{
        sealed_records::{
            RecordIdentity, RecordScope, SealedLimits, SecretBytes, load_systemd_key,
        },
        working_files::immutable::private_records::PreparedPrivateRecord,
    };
    let (f, store) = fix1_private();
    let old = KeyId::new("example").unwrap();
    let new = KeyId::new("alternate").unwrap();
    let g = store.try_edit().unwrap();
    let tx = Transaction::new(&g, LIMITS);
    let selected = tx.inspect().unwrap();
    let reference = selected.desired.manifest().private().unwrap();
    let scope = RecordScope::new(STORE, &reference.record.to_string()).unwrap();
    let sealed = SealedLimits {
        max_plaintext_bytes: 10000,
        max_document_bytes: 10000,
    };
    let opened = g
        .open_private_record(
            RecordIdentity::new(scope, &reference.version.to_string()).unwrap(),
            reference.sha256.as_bytes(),
            tx.artifact_limits(),
            sealed,
        )
        .unwrap();
    let mut index: Value = serde_json::from_slice(opened.plaintext().expose_bytes()).unwrap();
    index["future_private_references"] = json!([index["records"][0][1].clone()]);
    let record = PreparedPrivateRecord::seal(
        &load_systemd_key(&old).unwrap(),
        opened.identity().scope(),
        &SecretBytes::new(serde_json::to_vec(&index).unwrap()),
        sealed,
    )
    .unwrap();
    let stored = g
        .install_private_record(&record, tx.artifact_limits())
        .unwrap();
    let replacement = PrivateReference {
        record: reference.record,
        version: stored
            .identity()
            .object_version()
            .to_string()
            .parse()
            .unwrap(),
        sha256: ContentHash::from_bytes(*stored.sha256()),
    };
    let bytes = selected
        .desired
        .manifest()
        .encode_with_private(Some(replacement));

    // Inspect only checks warnings on selected roles. Retain must check the
    // independently acquired history graph before it reserves a change.
    let mut history: Value = serde_json::from_slice(&bytes).unwrap();
    history["id"] = json!("future-history");
    let history_bytes = serde_json::to_vec(&history).unwrap();
    let manifest = PublicManifest::decode(&history_bytes).unwrap();
    assert!(manifest.warnings.is_empty());
    let history = ManifestRef {
        manifest: manifest.value.id().clone(),
        revision: manifest.value.revision().clone(),
        sha256: hash(&history_bytes),
    };
    g.install_immutable(
        &ImmutableTarget::manifest(history.manifest.as_str()).unwrap(),
        &history_bytes,
        tx.artifact_limits(),
    )
    .unwrap();
    let lease = store.provisioning_writer_lease().unwrap();
    let m = Maintenance::new(&g, STORE.parse().unwrap(), LIMITS);
    let before = tx.inspect().unwrap();
    assert_eq!(before.status, StartupStatus::Ready);
    assert!(before.warnings.is_empty());
    let inventory = g.discover_artifacts(LIMITS).unwrap();
    assert_eq!(
        m.retain(lease, before.digest, &[history], &old),
        Err(MaintenanceError::InvalidGraph)
    );
    assert_eq!(tx.inspect().unwrap().digest, before.digest);
    assert_eq!(g.discover_artifacts(LIMITS).unwrap(), inventory);
    assert!(
        g.read_maintenance(LIMITS.max_total_bytes)
            .unwrap()
            .is_none()
    );

    let mut state = selected.state;
    state.desired.sha256 = hash(&bytes);
    state.last_known_good = Some(state.desired.clone());
    f.put("manifests/first.json", &bytes);
    f.put("state.json", &state.encode().unwrap());
    assert!(tx.inspect().unwrap().private.warning_count() > 0);
    let original = g.read_state(10000).unwrap();
    assert!(
        m.prepare_rotation(lease, &old, &new).is_err(),
        "rotation accepted an authenticated unknown private-index selector"
    );
    assert_eq!(g.read_state(10000).unwrap(), original);
    assert_eq!(fs::read(f.0.join("manifests/first.json")).unwrap(), bytes);
}

#[test]
fn fix1_restore_plan_cannot_cross_trusted_store_uuid() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix1_restore_plan_cannot_cross_trusted_store_uuid",
    ) {
        return;
    }
    let (_s, source) = fix1_public("first");
    let (_a, a) = Fixture::new();
    let ag = a.try_edit().unwrap();
    let key = KeyId::new("example").unwrap();
    let plan = Maintenance::new(&ag, STORE.parse().unwrap(), LIMITS)
        .prepare_restore(
            a.provisioning_writer_lease().unwrap(),
            fix1_capture(&source),
            None,
            digest(&Transaction::new(&ag, LIMITS).inventory().unwrap()),
            &key,
        )
        .unwrap();
    let id = "31271e86-b1d8-490a-b576-008d69fa0499";
    let path = std::env::temp_dir().join(format!(
        "rptadv-fix1-other-{}",
        rptadv_peer_support::working_files::transaction::new_identity().unwrap()
    ));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let b = Fixture(path);
    let store = WorkingFiles::provision(&b.0, id.parse().unwrap()).unwrap();
    let g = store.try_edit().unwrap();
    let lease = store.provisioning_writer_lease().unwrap();
    let m = Maintenance::new(&g, id.parse().unwrap(), LIMITS);
    let working = digest(&Transaction::new(&g, LIMITS).inventory().unwrap());
    // The source is valid, but this destination was provisioned for the other store.
    let source_id = STORE.parse().unwrap();
    assert_eq!(
        Maintenance::new(&g, source_id, LIMITS)
            .prepare_restore(lease, fix1_capture(&source), None, working, &key)
            .err(),
        Some(MaintenanceError::Conflict)
    );
    assert_eq!(g.bootstrap_identity().unwrap(), Some(id.parse().unwrap()));

    // The inverse mix-up must not plan collection against the selected source.
    {
        let source_guard = source.try_edit().unwrap();
        let source_lease = source.provisioning_writer_lease().unwrap();
        assert_eq!(
            Maintenance::new(&source_guard, id.parse().unwrap(), LIMITS)
                .plan_gc(source_lease)
                .err(),
            Some(MaintenanceError::InvalidGraph)
        );
        assert!(
            Maintenance::new(&source_guard, source_id, LIMITS)
                .plan_gc(source_lease)
                .is_ok()
        );
    }
    let backup = fix1_capture(&source);
    assert_eq!(
        m.prepare_restore(lease, backup, None, working, &key).err(),
        Some(MaintenanceError::InvalidGraph)
    );
    assert_eq!(
        fix1_capture(&source).write_to(&g, lease),
        Err(MaintenanceError::Conflict)
    );
    assert_eq!(m.restore(lease, &plan), Err(MaintenanceError::Conflict));
    assert!(g.read_state(10000).unwrap().is_none());
    assert!(g.discover_artifacts(LIMITS).unwrap().is_empty());
}

#[test]
fn fix1_restore_rechecks_generated_path_conflicts_before_any_copy() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix1_restore_rechecks_generated_path_conflicts_before_any_copy",
    ) {
        return;
    }
    let (_s, source) = fix1_public("first");
    let key = KeyId::new("example").unwrap();
    for index in 0..2 {
        let (f, store) = Fixture::new();
        let g = store.try_edit().unwrap();
        let m = Maintenance::new(&g, STORE.parse().unwrap(), LIMITS);
        let proof = store.provisioning_writer_lease().unwrap();
        let plan = m
            .prepare_restore(
                proof,
                fix1_capture(&source),
                None,
                digest(&Transaction::new(&g, LIMITS).inventory().unwrap()),
                &key,
            )
            .unwrap();
        let path = plan.generated_paths()[index].to_owned();
        f.put(&path, b"post-prepare immutable conflict");
        let inventory = g.discover_artifacts(LIMITS).unwrap();
        assert_eq!(
            m.restore(proof, &plan).err(),
            Some(MaintenanceError::Conflict)
        );
        assert_eq!(
            g.discover_artifacts(LIMITS).unwrap(),
            inventory,
            "restore copied backup bytes before rechecking its generated manifest/journal"
        );
        assert!(g.read_state(10000).unwrap().is_none());
        assert_eq!(
            fs::read(f.0.join(path)).unwrap(),
            b"post-prepare immutable conflict"
        );
    }
}

#[test]
fn fix1_restore_preserves_destination_confirmed_lkg_role() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix1_restore_preserves_destination_confirmed_lkg_role",
    ) {
        return;
    }
    let key = KeyId::new("example").unwrap();
    for absent in [false, true] {
        let (_s, source) = fix1_public("source-one");
        if absent {
            let g = source.try_edit().unwrap();
            let tx = Transaction::new(&g, LIMITS);
            let selected = tx.inspect().unwrap();
            let mut state = selected.state;
            state.last_known_good = None;
            state.activation = Activation::Pending;
            g.replace_state(
                Some(selected.digest.as_bytes()),
                &state.encode().unwrap(),
                10000,
            )
            .unwrap();
        }
        let (_d, dest) = fix1_public("target-one");
        let g = dest.try_edit().unwrap();
        let m = Maintenance::new(&g, STORE.parse().unwrap(), LIMITS);
        let previous = m.capture().unwrap();
        let lkg = previous.state().last_known_good.clone();
        let plan = m
            .prepare_restore(
                dest.provisioning_writer_lease().unwrap(),
                fix1_capture(&source),
                Some(previous.digest()),
                digest(&Transaction::new(&g, LIMITS).inventory().unwrap()),
                &key,
            )
            .unwrap();
        let result = m
            .restore(dest.provisioning_writer_lease().unwrap(), &plan)
            .unwrap();
        assert_eq!(
            result.last_known_good, lkg,
            "restore replaced the destination's confirmed LKG"
        );
        assert_eq!(result.activation, Activation::Pending);
    }
}

#[test]
fn restore_rejects_a_plan_after_the_destination_selector_changes() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::restore_rejects_a_plan_after_the_destination_selector_changes",
    ) {
        return;
    }
    let (source_fixture, source) = fix1_public("source-one");
    let (destination, dest) = fix1_public("target-one");
    let guard = dest.try_edit().unwrap();
    let lease = dest.provisioning_writer_lease().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let key = KeyId::new("example").unwrap();
    let history =
        crate::configuration_transaction::tests::maintenance::fix1_orphan(&guard, "target-history");
    let previous_selector = fs::read(destination.0.join("state.json")).unwrap();
    let previous = maintenance.capture().unwrap().digest();
    let working = digest(&tx.inventory().unwrap());
    let plan = maintenance
        .prepare_restore(lease, fix1_capture(&source), Some(previous), working, &key)
        .unwrap();

    maintenance
        .retain(lease, previous, &[history], &key)
        .unwrap();
    let current = maintenance.capture().unwrap().digest();
    let inventory = guard.discover_artifacts(LIMITS).unwrap();
    assert_ne!(previous, current);
    assert_eq!(
        maintenance
            .prepare_restore(lease, fix1_capture(&source), Some(previous), working, &key)
            .err(),
        Some(MaintenanceError::Conflict)
    );
    assert_eq!(
        maintenance.restore(lease, &plan).err(),
        Some(MaintenanceError::Conflict)
    );
    assert_eq!(maintenance.capture().unwrap().digest(), current);
    assert_eq!(digest(&tx.inventory().unwrap()), working);
    assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), inventory);
    drop(guard);
    drop(dest);
    drop(source);
    let mut request = fix3_request(&destination);
    let selected = command(1, &request, None).unwrap();
    request["other_root"] = json!(&source_fixture.0);
    request["expected_state_sha256"] = selected["state_sha256"].clone();
    request["working_sha256"] = selected["working_sha256"].clone();
    request["write_key_id"] = json!("example");
    let interrupt = |point| {
        if point == Boundary::Pointer {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert!(command(4, &request, Some(&interrupt)).is_err());
    let pending = fs::read(destination.0.join("state.json")).unwrap();
    assert!(
        StatePointer::decode(&pending)
            .unwrap()
            .value
            .journal
            .is_some()
    );
    let receipt = fs::read(destination.0.join("maintenance.json")).unwrap();
    {
        let record: Value = serde_json::from_slice(&receipt).unwrap();
        let work = &record["pending"]["restore"];
        let size = work["pending_state"].as_str().unwrap().len() as u64;
        assert_eq!(size, pending.len() as u64);
        for other in [
            &record["final_state"],
            &work["manifest"]["bytes"],
            &work["journal"]["bytes"],
        ] {
            assert!((other.as_str().unwrap().len() as u64) < size);
        }
        let store = WorkingFiles::open(&destination.0).unwrap();
        let guard = store.try_edit().unwrap();
        for (max_file_bytes, error) in [
            (size - 1, TransactionError::StorageFault),
            (size, TransactionError::Conflict),
        ] {
            let tx = Transaction::new(
                &guard,
                CaptureLimits {
                    max_file_bytes,
                    ..LIMITS
                },
            );
            assert_eq!(
                tx.ordinary_writer_admission(STORE.parse().unwrap()),
                Err(error)
            );
        }
        assert_eq!(
            fs::read(destination.0.join("maintenance.json")).unwrap(),
            receipt
        );
    }
    drop(source_fixture);
    for at_barrier in [false, true] {
        if !at_barrier {
            destination.put("state.json", &previous_selector);
        }
        let select_previous = |point| {
            if at_barrier && point == Boundary::IntentBarrier {
                destination.put("state.json", &previous_selector);
            }
            Ok(())
        };
        assert_eq!(
            command(4, &request, Some(&select_previous)),
            Err(MaintenanceError::Conflict)
        );
        assert_eq!(
            fs::read(destination.0.join("state.json")).unwrap(),
            previous_selector
        );
        assert_eq!(
            fs::read(destination.0.join("maintenance.json")).unwrap(),
            receipt
        );
        destination.put("state.json", &pending);
    }
    let completed = command(4, &request, None).unwrap();
    assert_eq!(command(4, &request, None).unwrap(), completed);
    assert_eq!(
        fs::read(destination.0.join("working/site/metadata.json")).unwrap(),
        prepared("source-one").1
    );
}

#[test]
fn restore_rechecks_working_files_and_directories_before_publication() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::restore_rechecks_working_files_and_directories_before_publication",
    ) {
        return;
    }
    let (source_fixture, source) = fix1_public("restore-source");
    let (fixture, dest) = fix1_public("restore-destination");
    let guard = dest.try_edit().unwrap();
    let lease = dest.provisioning_writer_lease().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let key = KeyId::new("example").unwrap();
    let before = maintenance.capture().unwrap();
    let approved = tx.inventory().unwrap();
    let working = digest(&approved);
    let selector = guard.read_state(LIMITS.max_file_bytes).unwrap();
    let artifacts = guard.discover_artifacts(LIMITS).unwrap();
    let receipt = || guard.read_maintenance(LIMITS.max_file_bytes).unwrap();
    let intent = receipt();
    let prepare = || {
        maintenance
            .prepare_restore(
                lease,
                fix1_capture(&source),
                Some(before.digest()),
                working,
                &key,
            )
            .unwrap()
    };
    let plan = prepare();
    let assert_unpublished = || {
        assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), selector);
        assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), artifacts);
        assert_eq!(receipt(), intent);
    };

    let metadata = "working/site/metadata.json";
    let original = fs::read(fixture.0.join(metadata)).unwrap();
    let mut edited: Value = serde_json::from_slice(&original).unwrap();
    edited["configuration"]["name"] = json!("Edited offline after restore approval");
    let edited = serde_json::to_vec(&edited).unwrap();
    fixture.put(metadata, &edited);
    assert_eq!(
        maintenance
            .prepare_restore(
                lease,
                fix1_capture(&source),
                Some(before.digest()),
                working,
                &key
            )
            .err(),
        Some(MaintenanceError::ExternalEdit)
    );
    assert_eq!(
        maintenance.restore(lease, &plan).err(),
        Some(MaintenanceError::ExternalEdit)
    );
    assert_unpublished();
    assert_eq!(fs::read(fixture.0.join(metadata)).unwrap(), edited);
    fixture.put(metadata, &original);

    let directory = fixture.0.join("working/ports");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let changed = tx.inventory().unwrap();
    assert_eq!(digest(&changed), working);
    assert_ne!(changed.directories(), approved.directories());
    assert_eq!(
        maintenance.restore(lease, &plan).err(),
        Some(MaintenanceError::ExternalEdit)
    );
    assert_unpublished();
    assert!(directory.is_dir());
    fs::remove_dir(&directory).unwrap();

    let competing = prepare();
    let interrupt = |point| {
        if point == Boundary::IntentBarrier {
            Err(TransactionError::DurabilityUnknown)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS)
            .with_checkpoint(&interrupt)
            .restore(lease, &plan)
            .err(),
        Some(MaintenanceError::DurabilityUnknown)
    );
    let pending = receipt().unwrap();
    assert_eq!(
        maintenance.restore(lease, &competing).err(),
        Some(MaintenanceError::Conflict)
    );
    assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), selector);
    assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), artifacts);
    assert_eq!(receipt(), Some(pending));

    let restored = maintenance.restore(lease, &plan).unwrap();
    assert_eq!(restored.activation, Activation::Pending);
    assert_eq!(restored.last_known_good, before.state().last_known_good);
    assert_eq!(
        fs::read(fixture.0.join(metadata)).unwrap(),
        fs::read(source_fixture.0.join(metadata)).unwrap()
    );
}

#[test]
fn rotation_preserves_distinct_retained_history() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::rotation_preserves_distinct_retained_history",
    ) {
        return;
    }
    let (fixture, store) = fix1_private();
    let guard = store.try_edit().unwrap();
    let lease = store.provisioning_writer_lease().unwrap();
    let old = KeyId::new("example").unwrap();
    let new = KeyId::new("alternate").unwrap();
    let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let history =
        crate::configuration_transaction::tests::maintenance::fix1_orphan(&guard, "history");
    let before = maintenance.capture().unwrap();
    let desired = before.state().desired.clone();
    maintenance
        .retain(
            lease,
            before.digest(),
            &[desired.clone(), history.clone(), history.clone()],
            &old,
        )
        .unwrap();
    let retained = maintenance.capture().unwrap();
    assert_eq!(retained.state().desired, desired);
    assert_eq!(retained.state().last_known_good.as_ref(), Some(&desired));
    assert_eq!(
        retained.state().retained_recovery,
        [desired.clone(), history.clone()]
    );

    let inventory = guard.discover_artifacts(LIMITS).unwrap();
    let receipt = guard.read_maintenance(LIMITS.max_file_bytes).unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let working = digest(&tx.inventory().unwrap());
    assert_eq!(
        maintenance.prepare_rotation(lease, &old, &old).err(),
        Some(MaintenanceError::Conflict)
    );
    assert_eq!(maintenance.capture().unwrap().digest(), retained.digest());
    assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), inventory);
    assert_eq!(
        guard.read_maintenance(LIMITS.max_file_bytes).unwrap(),
        receipt
    );
    assert_eq!(digest(&tx.inventory().unwrap()), working);
    for (path, bytes) in retained.artifacts() {
        assert_eq!(fs::read(fixture.0.join(path)).unwrap(), bytes);
    }

    let plan = maintenance.prepare_rotation(lease, &old, &new).unwrap();
    maintenance.rotate(lease, &plan).unwrap();
    let after = maintenance.capture().unwrap();
    let state = after.state();
    assert_eq!(state.desired.revision, desired.revision);
    assert_ne!(state.desired.manifest, desired.manifest);
    assert_eq!(state.last_known_good.as_ref(), Some(&state.desired));
    let [previous, original_history, rotated_history] = state.retained_recovery.as_slice() else {
        panic!("expected the previous selection and both physical versions of explicit history");
    };
    assert_eq!(previous, &desired);
    assert_eq!(original_history, &history);
    assert_eq!(rotated_history.revision, history.revision);
    assert_ne!(rotated_history.manifest, history.manifest);
    assert!(after.required_keys().contains(&old));
    assert!(after.required_keys().contains(&new));
}

#[test]
fn public_rotation_keeps_an_editor_save_after_working_inspection() {
    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "public_rotation_keeps_an_editor_save_after_working_inspection"
    )) {
        return;
    }
    let (fixture, owner) = fix1_public("before");
    let guard = owner.try_edit().unwrap();
    let lease = owner.provisioning_writer_lease().unwrap();
    let store = STORE.parse().unwrap();
    let maintenance = Maintenance::new(&guard, store, LIMITS);
    let before = maintenance.capture().unwrap();
    assert!(before.required_keys().is_empty());
    let plan = maintenance
        .prepare_rotation(
            lease,
            &KeyId::new("example").unwrap(),
            &KeyId::new("alternate").unwrap(),
        )
        .unwrap();
    let path = "working/site/metadata.json";
    let original = fs::read(fixture.0.join(path)).unwrap();
    let edited = prepared("editor-save").1;
    let receipt = guard.read_maintenance(LIMITS.max_total_bytes).unwrap();
    let artifacts = guard.discover_artifacts(LIMITS).unwrap();
    let save = |point| {
        if point == Boundary::MaintenanceWorkingInspected {
            fixture.put(path, &edited);
        }
        Ok(())
    };
    assert_eq!(
        Maintenance::new(&guard, store, LIMITS)
            .with_checkpoint(&save)
            .rotate(lease, &plan),
        Err(MaintenanceError::ExternalEdit)
    );
    assert_eq!(fs::read(fixture.0.join(path)).unwrap(), edited);
    assert_eq!(maintenance.capture().unwrap().digest(), before.digest());
    assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), artifacts);
    assert_eq!(
        guard.read_maintenance(LIMITS.max_total_bytes).unwrap(),
        receipt
    );

    fixture.put(path, &original);
    maintenance.rotate(lease, &plan).unwrap();
    assert_eq!(fs::read(fixture.0.join(path)).unwrap(), original);
    let after = maintenance.capture().unwrap();
    assert_ne!(after.digest(), before.digest());
    assert_eq!(
        after.state().desired.revision,
        before.state().desired.revision
    );
}

#[test]
fn rotation_rechecks_working_directories_and_retained_roots() {
    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "rotation_rechecks_working_directories_and_retained_roots"
    )) {
        return;
    }
    let (fixture, store) = fix1_private();
    let guard = store.try_edit().unwrap();
    let lease = store.provisioning_writer_lease().unwrap();
    let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
    let old_key = KeyId::new("example").unwrap();
    let new_key = KeyId::new("alternate").unwrap();
    let history =
        crate::configuration_transaction::tests::maintenance::fix1_orphan(&guard, "history");
    let before = maintenance.capture().unwrap();
    let plan = maintenance
        .prepare_rotation(lease, &old_key, &new_key)
        .unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let working = tx.inventory().unwrap();
    let persisted = || {
        (
            guard.read_state(LIMITS.max_file_bytes).unwrap(),
            guard.read_maintenance(LIMITS.max_total_bytes).unwrap(),
            guard.discover_artifacts(LIMITS).unwrap(),
        )
    };
    let saved = persisted();

    let directory = fixture.0.join("working/ports");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let changed = tx.inventory().unwrap();
    assert_eq!(digest(&changed), digest(&working));
    assert_ne!(changed.directories(), working.directories());
    assert_eq!(
        maintenance.rotate(lease, &plan),
        Err(MaintenanceError::ExternalEdit)
    );
    assert!(directory.is_dir());
    assert_eq!(persisted(), saved);
    fs::remove_dir(&directory).unwrap();

    maintenance
        .retain(
            lease,
            before.digest(),
            std::slice::from_ref(&history),
            &old_key,
        )
        .unwrap();
    let retained = maintenance.capture().unwrap();
    let pinned = persisted();
    assert_ne!(retained.digest(), before.digest());
    assert_eq!(
        maintenance.rotate(lease, &plan),
        Err(MaintenanceError::Conflict)
    );
    assert_eq!(persisted(), pinned);

    let plan = maintenance
        .prepare_rotation(lease, &old_key, &new_key)
        .unwrap();
    maintenance.rotate(lease, &plan).unwrap();
    let rotated = maintenance.capture().unwrap();
    assert_eq!(
        rotated.state().desired.revision,
        retained.state().desired.revision
    );
    assert_ne!(
        rotated.state().desired.manifest,
        retained.state().desired.manifest
    );
    assert!(rotated.state().retained_recovery.contains(&history));
    assert!(rotated.required_keys().contains(&new_key));
    assert_eq!(digest(&tx.inventory().unwrap()), digest(&working));
}

#[test]
fn retention_rejects_an_extra_root_and_replays_a_full_selection() {
    use crate::configuration_transaction::tests::maintenance::fix1_orphan;
    use rpt_advanced_core::config::resources::state::MAX_RETAINED_RECOVERY;

    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "retention_rejects_an_extra_root_and_replays_a_full_selection"
    )) {
        return;
    }
    let (fixture, store) = fix1_public("selected");
    let state = || fs::read(fixture.0.join("state.json")).unwrap();
    let receipt = fixture.0.join("maintenance.json");
    let original = state();
    let history = {
        let guard = store.try_edit().unwrap();
        let history = (0..=MAX_RETAINED_RECOVERY)
            .map(|i| fix1_orphan(&guard, &format!("h{i}")))
            .collect::<Vec<_>>();
        // Each history graph and the active graph have one manifest and one object.
        let limits = CaptureLimits {
            max_paths: 2 * (history.len() + 1),
            ..LIMITS
        };
        let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), limits);
        assert_eq!(
            maintenance.retain(
                store.provisioning_writer_lease().unwrap(),
                hash(&original),
                &history,
                &KeyId::new("example").unwrap()
            ),
            Err(MaintenanceError::Limits)
        );
        history
    };
    drop(store);
    assert_eq!(state(), original);
    assert!(!receipt.try_exists().unwrap());

    let mut request = fix3_request(&fixture);
    request["expected_state_sha256"] = command(1, &request, None).unwrap()["state_sha256"].clone();
    request["write_key_id"] = json!("example");
    let pins: Vec<_> = history
        .iter()
        .map(|r| {
            json!({
                "manifest":r.manifest.as_str(), "revision":r.revision.as_str(),
                "sha256":r.sha256.as_bytes().iter().map(|b|format!("{b:02x}")).collect::<String>()
            })
        })
        .collect();
    request["retained_recovery"] = json!(pins);
    assert_eq!(command(6, &request, None), Err(MaintenanceError::Limits));
    assert_eq!(state(), original);
    assert!(!receipt.try_exists().unwrap());

    request["retained_recovery"] = json!(&pins[..MAX_RETAINED_RECOVERY]);
    let completed = command(6, &request, None).unwrap();
    assert_eq!(completed["status"], "complete");
    let selected = state();
    let mut expected = StatePointer::decode(&original).unwrap().value;
    expected.retained_recovery = history[..MAX_RETAINED_RECOVERY].to_vec();
    assert_eq!(StatePointer::decode(&selected).unwrap().value, expected);
    let saved_receipt = fs::read(&receipt).unwrap();
    assert_eq!(command(6, &request, None).unwrap(), completed);
    request["retained_recovery"] = json!([]);
    assert_eq!(command(6, &request, None), Err(MaintenanceError::Conflict));
    assert_eq!(state(), selected);
    assert_eq!(fs::read(receipt).unwrap(), saved_receipt);
}

#[test]
fn retention_and_rotation_respect_distinct_history_limits() {
    use rpt_advanced_core::config::resources::state::MAX_RETAINED_RECOVERY;

    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "retention_and_rotation_respect_distinct_history_limits"
    )) {
        return;
    }
    let (_fixture, store) = fix1_public("selected");
    let guard = store.try_edit().unwrap();
    let lease = store.provisioning_writer_lease().unwrap();
    let id = STORE.parse().unwrap();
    let maintenance = Maintenance::new(&guard, id, LIMITS);
    let old_key = KeyId::new("example").unwrap();
    let new_key = KeyId::new("alternate").unwrap();
    let history = (0..MAX_RETAINED_RECOVERY / 2)
        .map(|i| {
            crate::configuration_transaction::tests::maintenance::fix1_orphan(
                &guard,
                &format!("history-{i}"),
            )
        })
        .collect::<Vec<_>>();
    let before = maintenance.capture().unwrap();
    let mut next = before.state().clone();
    next.retained_recovery.clone_from(&history);
    let narrowed = CaptureLimits {
        max_file_bytes: next.encode().unwrap().len() as u64 - 1,
        ..LIMITS
    };
    let inventory = guard.discover_artifacts(LIMITS).unwrap();
    let receipt = || guard.read_maintenance(LIMITS.max_total_bytes).unwrap();

    assert_eq!(
        Maintenance::new(&guard, id, narrowed).retain(lease, before.digest(), &history, &old_key),
        Err(MaintenanceError::Limits)
    );
    assert_eq!(maintenance.capture().unwrap().digest(), before.digest());
    assert!(receipt().is_none());
    assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), inventory);

    maintenance
        .retain(lease, before.digest(), &history, &old_key)
        .unwrap();
    let retained = maintenance.capture().unwrap();
    let pinned = receipt();
    assert_eq!(retained.state(), &next);
    assert_eq!(
        maintenance.retain(lease, before.digest(), &[], &old_key),
        Err(MaintenanceError::Conflict)
    );
    assert_eq!(
        maintenance
            .prepare_rotation(lease, &old_key, &new_key)
            .err(),
        Some(MaintenanceError::Limits)
    );
    assert_eq!(maintenance.capture().unwrap().digest(), retained.digest());
    assert_eq!(receipt(), pinned);
    assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), inventory);
}

#[test]
fn fix1_rotation_preflights_full_selected_graph_path_and_byte_union() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix1_rotation_preflights_full_selected_graph_path_and_byte_union",
    ) {
        return;
    }
    let old = KeyId::new("example").unwrap();
    let new = KeyId::new("alternate").unwrap();
    let (_probe, ps) = fix1_private();
    let union;
    {
        let g = ps.try_edit().unwrap();
        let m = Maintenance::new(&g, STORE.parse().unwrap(), LIMITS);
        let lease = ps.provisioning_writer_lease().unwrap();
        let plan = m.prepare_rotation(lease, &old, &new).unwrap();
        m.rotate(lease, &plan).unwrap();
        let b = m.capture().unwrap();
        union = (b.artifacts().count(), fix1_size(&b));
    }
    for paths in [true, false] {
        let (f, store) = fix1_private();
        let g = store.try_edit().unwrap();
        let before = g.read_state(10000).unwrap();
        let limits = if paths {
            CaptureLimits {
                max_paths: union.0 - 1,
                ..LIMITS
            }
        } else {
            CaptureLimits {
                max_total_bytes: union.1 - 1,
                ..LIMITS
            }
        };
        let m = Maintenance::new(&g, STORE.parse().unwrap(), limits);
        m.capture().unwrap(); // The existing selected half is independently admissible.
        let inventory = g.discover_artifacts(LIMITS).unwrap();
        assert_eq!(
            m.prepare_rotation(store.provisioning_writer_lease().unwrap(), &old, &new)
                .err(),
            Some(MaintenanceError::Limits),
            "rotation omitted retained originals from its final union budget"
        );
        assert_eq!(g.read_state(10000).unwrap(), before);
        assert_eq!(g.discover_artifacts(LIMITS).unwrap(), inventory);
        assert!(f.0.join("manifests/first.json").exists());
    }
}

#[test]
fn fix1_restore_preflights_full_selected_graph_path_and_byte_union() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix1_restore_preflights_full_selected_graph_path_and_byte_union",
    ) {
        return;
    }
    let key = KeyId::new("example").unwrap();
    let (_s, source) = fix1_public("backup-one");
    let (_probe, ps) = fix1_public("target-one");
    let union;
    {
        let g = ps.try_edit().unwrap();
        let m = Maintenance::new(&g, STORE.parse().unwrap(), LIMITS);
        let old = m.capture().unwrap();
        let plan = m
            .prepare_restore(
                ps.provisioning_writer_lease().unwrap(),
                fix1_capture(&source),
                Some(old.digest()),
                digest(&Transaction::new(&g, LIMITS).inventory().unwrap()),
                &key,
            )
            .unwrap();
        let fail = |point| {
            if point == Boundary::Pointer {
                Err(TransactionError::StorageFault)
            } else {
                Ok(())
            }
        };
        assert!(
            Maintenance::new(&g, STORE.parse().unwrap(), LIMITS)
                .with_checkpoint(&fail)
                .restore(ps.provisioning_writer_lease().unwrap(), &plan)
                .is_err()
        );
        let b = m.capture().unwrap();
        union = (b.artifacts().count(), fix1_size(&b));
    }
    for limits in [
        // Both existing graphs have two distinct paths. Their union also needs a selector.
        CaptureLimits {
            max_paths: 4,
            ..LIMITS
        },
        CaptureLimits {
            max_paths: union.0 - 1,
            ..LIMITS
        },
        CaptureLimits {
            max_total_bytes: union.1 - 1,
            ..LIMITS
        },
    ] {
        let (_f, dest) = fix1_public("target-one");
        let g = dest.try_edit().unwrap();
        let before = g.read_state(10000).unwrap();
        let inventory = g.discover_artifacts(LIMITS).unwrap();
        let m = Maintenance::new(&g, STORE.parse().unwrap(), limits);
        let previous = m.capture().unwrap();
        // Both input graphs fit these same limits independently; only their selected union exceeds them.
        let source_guard = source.try_edit().unwrap();
        let backup = Maintenance::new(&source_guard, STORE.parse().unwrap(), limits)
            .capture()
            .unwrap();
        assert_eq!(
            m.prepare_restore(
                dest.provisioning_writer_lease().unwrap(),
                backup,
                Some(previous.digest()),
                digest(&Transaction::new(&g, LIMITS).inventory().unwrap()),
                &key
            )
            .err(),
            Some(MaintenanceError::Limits),
            "restore omitted distinct destination roots from its final union budget"
        );
        assert_eq!(g.read_state(10000).unwrap(), before);
        assert_eq!(g.discover_artifacts(LIMITS).unwrap(), inventory);
    }
}

#[test]
fn restore_replans_after_receiver_limits_tighten() {
    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "restore_replans_after_receiver_limits_tighten"
    )) {
        return;
    }
    let key = KeyId::new("example").unwrap();
    let store = STORE.parse().unwrap();
    let (_source, source) = fix1_public("backup-one");
    let (destination, receiver) = fix1_public("target-one");
    let guard = receiver.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let previous = tx.inspect().unwrap();
    let selector = guard.read_state(LIMITS.max_file_bytes).unwrap();
    let inventory = guard.discover_artifacts(LIMITS).unwrap();
    let working = digest(&tx.inventory().unwrap());
    let path = destination.0.join("working/site/metadata.json");
    let original = fs::read(&path).unwrap();
    let lease = receiver.provisioning_writer_lease().unwrap();
    let plan = Maintenance::new(&guard, store, LIMITS)
        .prepare_restore(
            lease,
            fix1_capture(&source),
            Some(previous.digest),
            working,
            &key,
        )
        .unwrap();

    let narrowed = CaptureLimits {
        max_paths: LIMITS.max_paths - 1,
        max_path_bytes: LIMITS.max_path_bytes - 1,
        max_file_bytes: LIMITS.max_file_bytes - 1,
        max_total_bytes: LIMITS.max_total_bytes - 1,
    };
    for limits in [
        CaptureLimits {
            max_paths: narrowed.max_paths,
            ..LIMITS
        },
        CaptureLimits {
            max_path_bytes: narrowed.max_path_bytes,
            ..LIMITS
        },
        CaptureLimits {
            max_file_bytes: narrowed.max_file_bytes,
            ..LIMITS
        },
        CaptureLimits {
            max_total_bytes: narrowed.max_total_bytes,
            ..LIMITS
        },
    ] {
        assert_eq!(
            Maintenance::new(&guard, store, limits)
                .restore(lease, &plan)
                .err(),
            Some(MaintenanceError::Limits)
        );
        assert_eq!(guard.read_state(LIMITS.max_file_bytes).unwrap(), selector);
        assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), inventory);
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    let source_guard = source.try_edit().unwrap();
    let backup = Maintenance::new(&source_guard, store, narrowed)
        .capture()
        .unwrap();
    let maintenance = Maintenance::new(&guard, store, narrowed);
    let new_plan = maintenance
        .prepare_restore(lease, backup, Some(previous.digest), working, &key)
        .unwrap();
    let restored = maintenance.restore(lease, &new_plan).unwrap();
    assert_ne!(restored.desired.revision, previous.state.desired.revision);
    assert_eq!(restored.last_known_good, previous.state.last_known_good);
    assert_eq!(restored.activation, Activation::Pending);
    assert!(restored.journal.is_none());
    assert_eq!(fs::read(&path).unwrap(), prepared("backup-one").1);

    // Reapplying the same backup keeps the shared source graph just once.
    let backup = Maintenance::new(&source_guard, store, narrowed)
        .capture()
        .unwrap();
    let source_root = backup.state().desired.clone();
    let current = maintenance.capture().unwrap();
    let work = digest(&tx.inventory().unwrap());
    let repeat = maintenance
        .prepare_restore(lease, backup, Some(current.digest()), work, &key)
        .unwrap();
    let repeated = maintenance.restore(lease, &repeat).unwrap();
    assert_eq!(
        repeated.retained_recovery,
        [
            source_root,
            restored.desired.clone(),
            previous.state.desired.clone(),
        ]
    );
    assert_eq!(repeated.last_known_good, previous.state.last_known_good);
    assert_eq!(repeated.activation, Activation::Pending);
    assert_ne!(repeated.desired.revision, restored.desired.revision);
}

#[test]
fn fix1_restore_carries_pending_port_directory_retirements() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix1_restore_carries_pending_port_directory_retirements",
    ) {
        return;
    }
    use rpt_advanced_core::config::resources::PortKey;
    let (_s, source) = fix1_public("first");
    let (f, dest) = Fixture::new();
    let g = dest.try_edit().unwrap();
    let tx = Transaction::new(&g, LIMITS);
    let port: ResourceId = "42000000-0000-4000-8000-000000000001".parse().unwrap();
    let site: ResourceId = SITE.parse().unwrap();
    let (base, site_bytes) = prepared("with-port");
    let port_bytes = json!({"id":port.to_string(),"kind":"metadata","key":"removed",
        "configuration":{"name":"removed","inherit_from":"site"}})
    .to_string()
    .into_bytes();
    let manifest = PublicManifest::new(
        "with-port".parse().unwrap(),
        "with-port".parse().unwrap(),
        site,
        &[(port, PortKey::new("removed"))],
        [
            (
                base.registry().by_id(site).unwrap(),
                base.reference(site).cloned(),
            ),
            (
                ResourceBinding {
                    id: port,
                    scope: ResourceScope::Port(port),
                    kind: ResourceKind::Metadata,
                },
                Some(ObjectReference::new(
                    "with-port".parse().unwrap(),
                    hash(&port_bytes),
                )),
            ),
        ],
    )
    .unwrap();
    tx.commit(
        Admission::Provision {
            store: STORE.parse().unwrap(),
        },
        &tx.inventory().unwrap(),
        &manifest,
        &[(site, &site_bytes), (port, &port_bytes)],
        JOURNAL.parse().unwrap(),
    )
    .unwrap();
    activate(&tx);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(f.0.join(format!("working/ports/{port}/protocols")))
        .unwrap();
    let selected = tx.inspect().unwrap();
    let (without, bytes) = prepared("without-port");
    tx.commit(
        Admission::Save {
            state: selected.digest,
        },
        &tx.inventory().unwrap(),
        &without,
        &[(site, &bytes)],
        rptadv_peer_support::working_files::transaction::new_identity()
            .unwrap()
            .to_string()
            .parse()
            .unwrap(),
    )
    .unwrap();
    let interrupted = tx.inspect().unwrap();
    let journal = interrupted.journal.as_ref().unwrap();
    assert!(
        journal
            .prune_directories
            .iter()
            .any(|p| p == &format!("ports/{port}/protocols"))
    );
    let retirement = format!("journals/{}.json", journal.id);
    let retirement_bytes = fs::read(f.0.join(&retirement)).unwrap();
    let selector = fs::read(f.0.join("state.json")).unwrap();
    let inventory = g.discover_artifacts(LIMITS).unwrap();
    drop(g);
    drop(dest);

    let mut request = fix3_request(&f);
    request["expected_state_sha256"] = command(1, &request, None).unwrap()["state_sha256"].clone();
    let interrupt_gc = |point| {
        if point == Boundary::IntentBarrier {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        command(2, &request, Some(&interrupt_gc)),
        Err(MaintenanceError::DurabilityUnknown)
    );
    assert_eq!(
        command(1, &request, None).unwrap()["maintenance"]["status"],
        "pending"
    );
    let no_removals = json!({"status":"complete","removed":0});
    assert_eq!(command(2, &request, None).unwrap(), no_removals);
    assert_eq!(command(2, &request, None).unwrap(), no_removals);
    assert_eq!(fs::read(f.0.join("state.json")).unwrap(), selector);
    assert_eq!(fs::read(f.0.join(&retirement)).unwrap(), retirement_bytes);
    assert!(f.0.join(format!("working/ports/{port}/protocols")).is_dir());

    let dest = WorkingFiles::open(&f.0).unwrap();
    let lease = dest.try_writer_lease().unwrap();
    let g = dest.try_edit().unwrap();
    let tx = Transaction::new(&g, LIMITS);
    assert_eq!(g.discover_artifacts(LIMITS).unwrap(), inventory);
    let m = Maintenance::new(&g, STORE.parse().unwrap(), LIMITS);
    let key = KeyId::new("example").unwrap();
    let plan = m
        .prepare_restore(
            &lease,
            fix1_capture(&source),
            Some(interrupted.digest),
            digest(&tx.inventory().unwrap()),
            &key,
        )
        .unwrap();
    m.restore(&lease, &plan).unwrap();
    assert!(
        !f.0.join(format!("working/ports/{port}")).exists(),
        "superseding restore lost the pending journal's port-directory retirements"
    );

    let accepted = m.capture().unwrap();
    let working = tx.inventory().unwrap();
    let garbage = m.plan_gc(&lease).unwrap();
    assert!(garbage.paths().any(|path| path == retirement));
    m.collect(&lease, &garbage).unwrap();
    assert!(!f.0.join(&retirement).exists());
    assert_eq!(m.capture().unwrap().digest(), accepted.digest());
    for (path, bytes) in accepted.artifacts() {
        assert_eq!(fs::read(f.0.join(path)).unwrap(), bytes);
    }
    let after = tx.inventory().unwrap();
    assert_eq!(digest(&after), digest(&working));
    assert_eq!(after.directories(), working.directories());
}

#[test]
fn fix2_restore_rejects_reference_free_registry_over_receiver_limit() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix2_restore_rejects_reference_free_registry_over_receiver_limit",
    ) {
        return;
    }
    let (_fixture, source) = Fixture::new();
    {
        let guard = source.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        let (base, bytes) = prepared("registry");
        let site = SITE.parse().unwrap();
        let mut rows = vec![(
            base.registry().by_id(site).unwrap(),
            base.reference(site).cloned(),
        )];
        for kind in [
            ResourceKind::Radio,
            ResourceKind::RxAudio,
            ResourceKind::TxAudio,
            ResourceKind::Control,
        ] {
            let id = rptadv_peer_support::working_files::transaction::new_identity()
                .unwrap()
                .to_string()
                .parse()
                .unwrap();
            rows.push((
                ResourceBinding {
                    id,
                    scope: ResourceScope::Site(site),
                    kind,
                },
                None,
            ));
        }
        let manifest =
            PublicManifest::new(base.id().clone(), base.revision().clone(), site, &[], rows)
                .unwrap();
        tx.commit(
            Admission::Provision {
                store: STORE.parse().unwrap(),
            },
            &tx.inventory().unwrap(),
            &manifest,
            &[(site, &bytes)],
            JOURNAL.parse().unwrap(),
        )
        .unwrap();
        activate(&tx);
        assert_eq!(
            tx.inspect()
                .unwrap()
                .desired
                .manifest()
                .registry()
                .bindings()
                .len(),
            5
        );
    }
    let backup = fix1_capture(&source);
    assert_eq!(backup.artifacts().count(), 2);
    let (_empty, dest) = Fixture::new();
    let guard = dest.try_edit().unwrap();
    let limits = CaptureLimits {
        max_paths: 5,
        ..LIMITS
    };
    let receiver = Maintenance::new(&guard, STORE.parse().unwrap(), limits);
    let working = Transaction::new(&guard, limits).inventory().unwrap();
    let prepared = receiver.prepare_restore(
        dest.provisioning_writer_lease().unwrap(),
        backup,
        None,
        digest(&working),
        &KeyId::new("example").unwrap(),
    );
    assert_eq!(
        prepared.err(),
        Some(MaintenanceError::Limits),
        "restore prepared a graph the receiving manifest loader cannot read"
    );
    assert!(guard.discover_artifacts(LIMITS).unwrap().is_empty());
    assert!(guard.read_state(10000).unwrap().is_none());
}

#[test]
fn fix2_restore_rechecks_working_directory_budget_before_apply() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix2_restore_rechecks_working_directory_budget_before_apply",
    ) {
        return;
    }
    let (_source_fixture, source) = fix1_public("working-layout");
    let (fixture, dest) = Fixture::new();
    for suffix in 1..=3 {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(fixture.0.join(format!(
                "working/ports/42000000-0000-4000-8000-00000000000{suffix}"
            )))
            .unwrap();
    }
    let guard = dest.try_edit().unwrap();
    let limits = CaptureLimits {
        max_paths: 5,
        ..LIMITS
    };
    let working = Transaction::new(&guard, limits).inventory().unwrap();
    assert_eq!(working.directories().unwrap().len(), 4);
    let store = STORE.parse().unwrap();
    let lease = dest.provisioning_writer_lease().unwrap();
    let source_guard = source.try_edit().unwrap();
    let backup = Maintenance::new(&source_guard, store, limits)
        .capture()
        .unwrap();
    let plan = Maintenance::new(&guard, store, LIMITS)
        .prepare_restore(
            lease,
            backup,
            None,
            digest(&working),
            &KeyId::new("example").unwrap(),
        )
        .unwrap();
    // The four empty port directories fit now. Restoring site/metadata.json adds a fifth directory and a file.
    let result = Maintenance::new(&guard, store, limits).restore(lease, &plan);
    assert!(
        guard.discover_artifacts(LIMITS).unwrap().is_empty(),
        "restore copied artifacts before admitting the receiving working layout"
    );
    assert!(guard.read_state(10000).unwrap().is_none());
    assert_eq!(result.err(), Some(MaintenanceError::Limits));
}

use crate::configuration_transaction::maintenance::execute_test_request as command;

fn fix3_request(fixture: &Fixture) -> Value {
    json!({"store_root": fixture.0, "store_uuid": STORE})
}

#[test]
fn completed_rotation_returns_the_new_selector_and_preserves_its_receipt_on_stale_gc() {
    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "completed_rotation_returns_the_new_selector_and_preserves_its_receipt_on_stale_gc"
    )) {
        return;
    }
    let (fixture, store) = fix1_private();
    drop(store);
    let mut request = fix3_request(&fixture);
    let before = command(1, &request, None).unwrap()["state_sha256"].clone();
    request["expected_state_sha256"] = before.clone();
    request["write_key_id"] = json!("example");
    request["new_key_id"] = json!("alternate");
    let result = command(5, &request, None).unwrap();
    let inspected = command(1, &request, None).unwrap();
    assert_eq!(result["status"], "complete");
    assert_ne!(result["state_sha256"], before);
    for field in ["state_sha256", "required_key_ids", "artifacts"] {
        assert_eq!(result[field], inspected[field]);
    }
    assert!(
        result["required_key_ids"]
            .as_array()
            .unwrap()
            .contains(&json!("alternate"))
    );
    let receipt = fs::read(fixture.0.join("maintenance.json")).unwrap();
    assert_eq!(command(2, &request, None), Err(MaintenanceError::Conflict));
    assert_eq!(command(5, &request, None).unwrap(), result);
    assert_eq!(
        fs::read(fixture.0.join("maintenance.json")).unwrap(),
        receipt
    );
}

#[test]
fn fix3_rotation_resumes_exact_sealed_versions_after_owner_is_dropped() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix3_rotation_resumes_exact_sealed_versions_after_owner_is_dropped",
    ) {
        return;
    }
    let (fixture, store) = fix1_private();
    let original = {
        let guard = store.try_edit().unwrap();
        guard.discover_artifacts(LIMITS).unwrap()
    };
    drop(store);
    let mut request = fix3_request(&fixture);
    request["expected_state_sha256"] = command(1, &request, None).unwrap()["state_sha256"].clone();
    request["write_key_id"] = json!("example");
    request["new_key_id"] = json!("alternate");
    let fail = |point| {
        if point == Boundary::PrivateArtifacts {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert!(command(5, &request, Some(&fail)).is_err());
    let installed: Vec<_> = {
        let owner = WorkingFiles::open(&fixture.0).unwrap();
        let guard = owner.try_edit().unwrap();
        guard
            .discover_artifacts(LIMITS)
            .unwrap()
            .into_iter()
            .filter(|p| p.starts_with("private/") && !original.contains(p))
            .map(|p| {
                let bytes = fs::read(fixture.0.join(&p)).unwrap();
                (p, bytes)
            })
            .collect()
    };
    assert_eq!(installed.len(), 2);
    let selector = fs::read(fixture.0.join("state.json")).unwrap();
    let receipt = fs::read(fixture.0.join("maintenance.json")).unwrap();

    let record: Value = serde_json::from_slice(&receipt).unwrap();
    let frozen = &record["pending"]["rotate"]["ciphertext"][0];
    let path = frozen["path"].as_str().unwrap();
    let scope = path.rsplit_once('/').unwrap().0;
    let original_path = original
        .iter()
        .find(|p| {
            p.rsplit_once('/')
                .is_some_and(|(parent, _)| parent == scope)
        })
        .unwrap();
    let mut envelope: Value = serde_json::from_str(frozen["bytes"].as_str().unwrap()).unwrap();
    envelope["future_metadata"] = json!(true);
    for replacement in [
        json!({
            "path": original_path,
            "bytes": fs::read_to_string(fixture.0.join(original_path)).unwrap(),
        }),
        json!({"path": path, "bytes": envelope.to_string()}),
    ] {
        let mut changed = record.clone();
        changed["pending"]["rotate"]["ciphertext"][0] = replacement;
        let changed = serialize_receipt_fixture(&changed).unwrap();
        fixture.put("maintenance.json", &changed);
        assert_eq!(
            command(5, &request, None),
            Err(MaintenanceError::InvalidGraph)
        );
        assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), selector);
        assert_eq!(
            fs::read(fixture.0.join("maintenance.json")).unwrap(),
            changed
        );
        for (path, bytes) in &installed {
            assert_eq!(fs::read(fixture.0.join(path)).unwrap(), *bytes);
        }
    }
    fixture.put("maintenance.json", &receipt);

    let ports = fixture.0.join("working/ports");
    fs::DirBuilder::new().mode(0o700).create(&ports).unwrap();
    assert_eq!(
        command(5, &request, None),
        Err(MaintenanceError::Conflict),
        "retry must use the directory inventory it reserved with the ciphertext"
    );
    assert!(ports.is_dir());
    assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), selector);
    assert_eq!(
        fs::read(fixture.0.join("maintenance.json")).unwrap(),
        receipt
    );
    for (path, bytes) in &installed {
        assert_eq!(fs::read(fixture.0.join(path)).unwrap(), *bytes);
    }
    fs::remove_dir(&ports).unwrap();

    command(5, &request, None).unwrap();
    let owner = WorkingFiles::open(&fixture.0).unwrap();
    let selected = fix1_capture(&owner);
    for (path, bytes) in installed {
        assert!(
            selected.artifacts().any(|(p, b)| p == path && b == bytes),
            "fresh rotation did not select the exact ciphertext installed by the first request"
        );
    }
}

#[test]
fn bounded_retain_preserves_an_interrupted_multi_root_rotation() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::bounded_retain_preserves_an_interrupted_multi_root_rotation",
    ) {
        return;
    }
    let (fixture, owner) = fix1_private();
    let key = KeyId::new("example").unwrap();
    let store = STORE.parse().unwrap();
    {
        let guard = owner.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
        let mut pins = vec![tx.inspect().unwrap().state.desired];
        commit_account(
            &tx,
            "next",
            Some((INSTANCE, 123)),
            &[write(
                Some(json!("x".repeat(1600))),
                INSTANCE.parse().unwrap(),
                CredentialSlot::AllStarLink,
            )],
        )
        .unwrap();
        activate(&tx);
        for revision in ["recovery-a", "recovery-b", "recovery-c"] {
            pins.push(
                crate::configuration_transaction::tests::maintenance::fix1_orphan(&guard, revision),
            );
        }
        Maintenance::new(&guard, store, LIMITS)
            .retain(
                owner.provisioning_writer_lease().unwrap(),
                tx.inspect().unwrap().digest,
                &pins,
                &key,
            )
            .unwrap();
    }
    drop(owner);
    let mut request = fix3_request(&fixture);
    request["expected_state_sha256"] = command(1, &request, None).unwrap()["state_sha256"].clone();
    request["write_key_id"] = json!("example");
    request["new_key_id"] = json!("alternate");
    let interrupt = |point| {
        if point == Boundary::IntentRename {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        command(5, &request, Some(&interrupt)),
        Err(MaintenanceError::DurabilityUnknown)
    );

    let receipt_path = fixture.0.join("maintenance.json");
    let selector_path = fixture.0.join("state.json");
    let receipt = fs::read(&receipt_path).unwrap();
    let selector = fs::read(&selector_path).unwrap();
    let record: Value = serde_json::from_slice(&receipt).unwrap();
    let rotation = &record["pending"]["rotate"];
    let sealed = rotation["ciphertext"].as_array().unwrap();
    let manifests = rotation["manifests"].as_array().unwrap().len();
    let directories = record["working"]["directories"].as_array().unwrap().len();
    let terminal_size = record["final_state"].as_str().unwrap().len();
    let private_path = sealed[0]["path"].as_str().unwrap().len();
    assert!(directories > 1 && directories < sealed.len() && sealed.len() < manifests);
    assert!(
        sealed
            .iter()
            .any(|blob| blob["bytes"].as_str().unwrap().len() > terminal_size)
    );
    {
        let owner = WorkingFiles::open(&fixture.0).unwrap();
        let lease = owner.try_writer_lease().unwrap();
        let guard = owner.try_edit().unwrap();
        let inventory = guard.discover_artifacts(LIMITS).unwrap();
        let bounded = |limits| {
            Maintenance::new(&guard, store, limits).retain(&lease, hash(&selector), &[], &key)
        };
        for limit in [
            directories - 1,
            sealed.len() - 1,
            manifests - 1,
            manifests + sealed.len() - 1,
        ] {
            assert_eq!(
                bounded(CaptureLimits {
                    max_paths: limit,
                    ..LIMITS
                }),
                Err(MaintenanceError::Limits)
            );
        }
        for limits in [
            CaptureLimits {
                max_path_bytes: private_path - 1,
                ..LIMITS
            },
            CaptureLimits {
                max_file_bytes: terminal_size as u64,
                ..LIMITS
            },
        ] {
            assert_eq!(bounded(limits), Err(MaintenanceError::Limits));
        }
        assert_eq!(bounded(LIMITS), Err(MaintenanceError::Conflict));
        assert_eq!(guard.discover_artifacts(LIMITS).unwrap(), inventory);
        assert_eq!(fs::read(&receipt_path).unwrap(), receipt);
        assert_eq!(fs::read(&selector_path).unwrap(), selector);
    }
    let record_scope = |blob: &Value| {
        blob["path"]
            .as_str()
            .unwrap()
            .rsplit_once('/')
            .unwrap()
            .0
            .to_owned()
    };
    let scope = record_scope(&sealed[0]);
    let another_version = sealed
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, blob)| record_scope(blob) == scope)
        .map(|(index, _)| index)
        .unwrap();
    let mut versions = record.clone();
    versions["pending"]["rotate"]["ciphertext"]
        .as_array_mut()
        .unwrap()
        .swap(0, another_version);

    let previous_path = "manifests/recovery-a.json";
    let history_position = rotation["manifests"]
        .as_array()
        .unwrap()
        .iter()
        .position(|blob| {
            let manifest: Value = serde_json::from_str(blob["bytes"].as_str().unwrap()).unwrap();
            manifest["revision"] == "recovery-a"
        })
        .unwrap();
    let mut history = record.clone();
    history["pending"]["rotate"]["manifests"][history_position] = json!({
        "path": previous_path,
        "bytes": fs::read_to_string(fixture.0.join(previous_path)).unwrap()
    });

    for (changed, error) in [
        (versions, MaintenanceError::InvalidGraph),
        (history, MaintenanceError::Conflict),
    ] {
        let changed = serialize_receipt_fixture(&changed).unwrap();
        fixture.put("maintenance.json", &changed);
        assert_eq!(command(5, &request, None), Err(error));
        assert_eq!(fs::read(&receipt_path).unwrap(), changed);
        assert_eq!(fs::read(&selector_path).unwrap(), selector);
    }
    fixture.put("maintenance.json", &receipt);

    let result = command(5, &request, None).unwrap();
    assert_eq!(result["status"], "complete");
    assert_eq!(command(5, &request, None).unwrap(), result);
    let owner = WorkingFiles::open(&fixture.0).unwrap();
    let guard = owner.try_edit().unwrap();
    let new_key = KeyId::new("alternate").unwrap();
    let selected = Transaction::new(&guard, LIMITS)
        .with_write_key(&new_key)
        .inspect()
        .unwrap();
    assert_eq!(
        selected
            .private
            .configured(INSTANCE.parse().unwrap(), CredentialSlot::AllStarLink),
        Some(true)
    );
}

#[test]
fn gc_resumes_between_removing_a_forgotten_credential_leaf_and_its_index() {
    use rpt_advanced_core::config::resources::manifest::PrivateReference;

    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::gc_resumes_between_removing_a_forgotten_credential_leaf_and_its_index",
    ) {
        return;
    }
    let (fixture, store) = fix1_private();
    let old = KeyId::new("example").unwrap();
    let new = KeyId::new("alternate").unwrap();
    let (leaf, index, manifest, selected) = {
        let guard = store.try_edit().unwrap();
        let lease = store.provisioning_writer_lease().unwrap();
        let tx = Transaction::new(&guard, LIMITS).with_write_key(&old);
        let before = tx.inspect().unwrap();
        let credentials = before.private.credentials().unwrap();
        let index = credentials.reference().unwrap();
        let leaf = credentials.references().find(|r| *r != index).unwrap();
        let path = |r: PrivateReference| format!("private/{}/{}.sealed.json", r.record, r.version);
        let manifest = format!("manifests/{}.json", before.state.desired.manifest.as_str());
        let m = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
        m.rotate(lease, &m.prepare_rotation(lease, &old, &new).unwrap())
            .unwrap();
        let rotated = m.capture().unwrap();
        assert!(
            rotated
                .state()
                .retained_recovery
                .contains(&before.state.desired)
        );
        m.retain(lease, rotated.digest(), &[], &new).unwrap();
        (path(leaf), path(index), manifest, m.capture().unwrap())
    };
    drop(store);
    let mut request = fix3_request(&fixture);
    request["expected_state_sha256"] = command(1, &request, None).unwrap()["state_sha256"].clone();

    // Each request opens a fresh owner. Stop after each encrypted unlink and
    // require its parent registration evidence to survive that interruption.
    for (removed, parent) in [(&leaf, &index), (&index, &manifest)] {
        let fail = |point| {
            if point == Boundary::Garbage && !fixture.0.join(removed).exists() {
                Err(TransactionError::StorageFault)
            } else {
                Ok(())
            }
        };
        assert!(command(2, &request, Some(&fail)).is_err());
        assert!(!fixture.0.join(removed).exists());
        assert!(fixture.0.join(parent).is_file());
        if removed == &leaf {
            {
                let owner = WorkingFiles::open(&fixture.0).unwrap();
                let lease = owner.try_writer_lease().unwrap();
                let guard = owner.try_edit().unwrap();
                let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS);
                assert_eq!(
                    maintenance.plan_gc(&lease).err(),
                    Some(MaintenanceError::SecretsUnavailable)
                );
            }

            // The missing leaf requires the archived envelope's exact bytes.
            let receipt = fs::read(fixture.0.join("maintenance.json")).unwrap();
            let mut edited: Value = serde_json::from_slice(&receipt).unwrap();
            let witness = edited["pending"]["gc"]["registered"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|artifact| artifact["path"].as_str() == Some(leaf.as_str()))
                .unwrap();
            let mut bytes = witness["bytes"].as_str().unwrap().to_owned();
            bytes.push('\n');
            witness["bytes"] = Value::String(bytes);
            let edited = serialize_receipt_fixture(&edited).unwrap();
            fixture.put("maintenance.json", &edited);
            assert_eq!(
                command(1, &fix3_request(&fixture), None).unwrap()["maintenance"]["status"],
                "pending"
            );
            assert_eq!(
                command(2, &request, None),
                Err(MaintenanceError::SecretsUnavailable)
            );
            assert_eq!(
                fs::read(fixture.0.join("maintenance.json")).unwrap(),
                edited
            );
            assert!(fixture.0.join(parent).is_file());
            assert!(!fixture.0.join(removed).exists());
            fixture.put("maintenance.json", &receipt);
        }
    }
    let completed = command(2, &request, None).unwrap();
    assert!(!fixture.0.join(manifest).exists());
    assert_eq!(command(2, &request, None).unwrap(), completed);
    assert_eq!(
        fix1_capture(&WorkingFiles::open(&fixture.0).unwrap()).digest(),
        selected.digest()
    );
    for (path, bytes) in selected.artifacts() {
        assert_eq!(fs::read(fixture.0.join(path)).unwrap(), bytes);
    }
}

#[test]
fn gc_retry_during_a_pending_save_checks_survivors_and_working_state() {
    let (fixture, owner) = fix1_public("confirmed");
    let (next, next_bytes) = prepared("pending");
    {
        let guard = owner.try_edit().unwrap();
        super::super::maintenance::fix1_orphan(&guard, "orphan");
        let tx = Transaction::new(&guard, LIMITS);
        let state = tx
            .commit(
                Admission::Save {
                    state: tx.inspect().unwrap().digest,
                },
                &tx.inventory().unwrap(),
                &next,
                &[(SITE.parse().unwrap(), &next_bytes)],
                JOURNAL.parse().unwrap(),
            )
            .unwrap();
        assert!(state.journal.is_some());
    }
    drop(owner);
    let inspect = || command(1, &fix3_request(&fixture), None).unwrap();
    let collect = |expected: &Value| {
        let mut request = fix3_request(&fixture);
        request["expected_state_sha256"] = expected.clone();
        command(2, &request, None)
    };
    let before = inspect()["state_sha256"].clone();
    let zero = collect(&before).unwrap();
    assert_eq!(zero["removed"], 0);
    let receipt = fixture.0.join("maintenance.json");
    let completed = fs::read(&receipt).unwrap();
    let rejected = |error| {
        assert_eq!(collect(&before), Err(error));
        assert_eq!(inspect()["state_sha256"], before);
        assert_eq!(fs::read(&receipt).unwrap(), completed);
    };

    let orphan = format!("objects/{SITE}/orphan.json");
    let original = fs::read(fixture.0.join(&orphan)).unwrap();
    fixture.put(&orphan, &prepared("changed").1);
    rejected(MaintenanceError::Conflict);
    fixture.put(&orphan, &original);

    let ports = fixture.0.join("working/ports");
    fs::DirBuilder::new().mode(0o700).create(&ports).unwrap();
    rejected(MaintenanceError::ExternalEdit);
    fs::remove_dir(ports).unwrap();
    assert_eq!(collect(&before).unwrap(), zero);

    let reconcile = |checkpoint: &dyn Fn(Boundary) -> Result<(), TransactionError>| {
        let owner = WorkingFiles::open(&fixture.0).unwrap();
        let guard = owner.try_edit().unwrap();
        Transaction::new(&guard, LIMITS)
            .with_checkpoint(checkpoint)
            .reconcile()
    };
    let interrupted = reconcile(&|point| {
        if point == Boundary::Working {
            Err(TransactionError::DurabilityUnknown)
        } else {
            Ok(())
        }
    });
    assert_eq!(interrupted, Err(TransactionError::DurabilityUnknown));
    assert_eq!(
        fs::read(fixture.0.join("working/site/metadata.json")).unwrap(),
        next_bytes
    );
    rejected(MaintenanceError::ExternalEdit);
    assert_eq!(fs::read(fixture.0.join(&orphan)).unwrap(), original);

    reconcile(&|_| Ok(())).unwrap();
    let after = inspect()["state_sha256"].clone();
    assert_ne!(after, before);
    assert!(collect(&after).unwrap()["removed"].as_u64().unwrap() >= 2);
    assert!(!fixture.0.join(orphan).exists());
    assert!(!fixture.0.join("manifests/orphan.json").exists());
    assert_eq!(
        fs::read(fixture.0.join("working/site/metadata.json")).unwrap(),
        next_bytes
    );
}

fn spawn_isolated_maintenance_test(test: &str) -> bool {
    // A parallel sibling's fork can retain our flock between parent close and child exec.
    const CHILD: &str = "RPTADV_TEST_ISOLATED_MAINTENANCE";
    if std::env::var_os(CHILD).as_deref() == Some(std::ffi::OsStr::new(test)) {
        return false;
    }
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, test)
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success() && report.contains("1 passed"),
        "{report}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    true
}

#[test]
fn fix3_gc_resumes_original_registered_candidates_after_owner_is_dropped() {
    if spawn_isolated_maintenance_test(
        "configuration_transaction::tests::private::maintenance::fix3_gc_resumes_original_registered_candidates_after_owner_is_dropped",
    ) {
        return;
    }
    let (fixture, store) = fix1_public("gc-selected");
    let state_path = fixture.0.join("state.json");
    let approved = fs::read(&state_path).unwrap();
    let prior_recovery = {
        let guard = store.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        tx.record_activation(&tx.inspect().unwrap(), Activation::RecoveryRequired)
            .unwrap();
        let recovery = fs::read(&state_path).unwrap();
        tx.record_activation(&tx.inspect().unwrap(), Activation::Confirmed)
            .unwrap();
        assert_ne!(recovery, approved);
        assert_eq!(fs::read(&state_path).unwrap(), approved);
        recovery
    };
    let survivor = format!("objects/{SITE}/unregistered.json");
    fixture.put(&survivor, b"unregistered survivor");
    let registered_paths = {
        let guard = store.try_edit().unwrap();
        crate::configuration_transaction::tests::maintenance::fix1_orphan(&guard, "gc-orphan");
        let plan = Maintenance::new(&guard, STORE.parse().unwrap(), LIMITS)
            .plan_gc(store.provisioning_writer_lease().unwrap())
            .unwrap();
        plan.paths().map(str::to_owned).collect::<Vec<_>>()
    };
    let orphan_manifest = "manifests/gc-orphan.json";
    let orphan_object = format!("objects/{SITE}/gc-orphan.json");
    assert!(registered_paths.iter().any(|path| path == orphan_manifest));
    assert!(registered_paths.contains(&orphan_object));
    drop(store);
    let mut request = fix3_request(&fixture);
    request["expected_state_sha256"] = command(1, &request, None).unwrap()["state_sha256"].clone();
    let (archive, archive_owner) = Fixture::new();
    drop(archive_owner);
    let backup_to = |source: &Fixture, destination: &Fixture| {
        let mut request = fix3_request(source);
        request["other_root"] = json!(destination.0);
        command(3, &request, None)
    };
    backup_to(&fixture, &archive).unwrap();
    let fail = |point| {
        if point == Boundary::Garbage && !fixture.0.join(orphan_manifest).exists() {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert!(command(2, &request, Some(&fail)).is_err());
    assert!(!fixture.0.join(orphan_manifest).exists());
    let receipt = fs::read(fixture.0.join("maintenance.json")).unwrap();
    // A matching public backup cannot republish the selected graph during pending collection.
    assert_eq!(
        backup_to(&archive, &fixture),
        Err(MaintenanceError::Conflict)
    );

    // A partial archive copy restores only its manifest, which names a different
    // version of the metadata bytes at the same immutable object path.
    let (manifest, _) = prepared("gc-orphan");
    let (_, different_bytes) = prepared("other-archived-name");
    let alternate = PublicManifest::new(
        manifest.id().clone(),
        manifest.revision().clone(),
        manifest.registry().site_id(),
        &[],
        [(
            manifest.registry().bindings().next().unwrap(),
            Some(ObjectReference::new(
                "gc-orphan".parse().unwrap(),
                hash(&different_bytes),
            )),
        )],
    )
    .unwrap()
    .encode();
    fixture.put(orphan_manifest, &alternate);
    assert!(!fixture.0.join(&orphan_object).exists());
    assert_eq!(
        command(2, &request, None),
        Err(MaintenanceError::InvalidGraph)
    );
    assert_eq!(
        fs::read(fixture.0.join(orphan_manifest)).unwrap(),
        alternate
    );
    assert_eq!(
        fs::read(fixture.0.join("maintenance.json")).unwrap(),
        receipt
    );
    assert_eq!(fs::read(&state_path).unwrap(), approved);
    fs::remove_file(fixture.0.join(orphan_manifest)).unwrap();
    fixture.put("state.json", &prior_recovery);
    assert_eq!(command(2, &request, None), Err(MaintenanceError::Conflict));
    assert_eq!(fs::read(&state_path).unwrap(), prior_recovery);
    assert_eq!(
        fs::read(fixture.0.join("maintenance.json")).unwrap(),
        receipt
    );
    assert_eq!(
        fs::read(fixture.0.join(&survivor)).unwrap(),
        b"unregistered survivor"
    );
    fixture.put("state.json", &approved);
    let added = format!("objects/{SITE}/added.json");
    fixture.put(&added, b"new after interruption");
    assert_eq!(command(2, &request, None), Err(MaintenanceError::Conflict));
    assert_eq!(
        fs::read(fixture.0.join(&added)).unwrap(),
        b"new after interruption"
    );
    fs::remove_file(fixture.0.join(added)).unwrap();
    fs::remove_file(fixture.0.join(&survivor)).unwrap();
    assert_eq!(command(2, &request, None), Err(MaintenanceError::Conflict));
    assert_eq!(
        fs::read(fixture.0.join("maintenance.json")).unwrap(),
        receipt
    );
    fixture.put(&survivor, b"unregistered survivor");
    // A public working directory may appear before the initial comparison or
    // after that comparison, while the original pending plan is reconstructed.
    let ports = fixture.0.join("working/ports");
    for (inspection, error) in [
        (1, MaintenanceError::ExternalEdit),
        (2, MaintenanceError::Conflict),
    ] {
        let seen = std::cell::Cell::new(0);
        let edit = |point| {
            if point == Boundary::MaintenanceWorkingInspected {
                seen.set(seen.get() + 1);
                if seen.get() == inspection {
                    fs::DirBuilder::new().mode(0o700).create(&ports).unwrap();
                }
            }
            Ok(())
        };
        assert_eq!(command(2, &request, Some(&edit)), Err(error));
        assert_eq!(seen.get(), inspection);
        assert!(ports.is_dir());
        assert_eq!(fs::read(&state_path).unwrap(), approved);
        assert_eq!(
            fs::read(fixture.0.join("maintenance.json")).unwrap(),
            receipt
        );
        fs::remove_dir(&ports).unwrap();
    }
    let resumed = command(2, &request, None).unwrap();
    assert_eq!(
        resumed["removed"],
        json!(registered_paths.len()),
        "fresh GC lost registration evidence or its original removal count"
    );
    for path in registered_paths {
        assert!(
            !fixture.0.join(path).exists(),
            "GC left a registered candidate"
        );
    }
    assert!(fixture.0.join("manifests/gc-selected.json").exists());
    assert_eq!(
        fs::read(fixture.0.join(survivor)).unwrap(),
        b"unregistered survivor"
    );

    assert_eq!(command(2, &request, None).unwrap(), resumed);
    let terminal_receipt = command(1, &request, None).unwrap()["maintenance"].clone();
    assert_eq!(terminal_receipt["status"], "completed");
    {
        let owner = WorkingFiles::open(&fixture.0).unwrap();
        let guard = owner.try_edit().unwrap();
        super::super::maintenance::fix1_orphan(&guard, "after-gc");
    }
    assert_eq!(
        command(2, &request, None),
        Err(MaintenanceError::Conflict),
        "a completed request must recheck its recorded survivor inventory"
    );
    assert_eq!(
        command(1, &request, None).unwrap()["maintenance"],
        terminal_receipt,
    );
    assert_eq!(
        fs::read(fixture.0.join(format!("objects/{SITE}/after-gc.json"))).unwrap(),
        prepared("after-gc").1,
    );
    assert!(fixture.0.join("manifests/after-gc.json").exists());
}

#[test]
fn fix3_restore_resumes_the_published_revision_after_owner_is_dropped() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix3_restore_resumes_the_published_revision_after_owner_is_dropped",
    ) {
        return;
    }
    let (source, owner) = fix1_public("restore-source");
    drop(owner);
    let (dest, owner) = Fixture::new();
    drop(owner);
    let mut request = fix3_request(&dest);
    request["other_root"] = json!(source.0);
    request["expected_state_sha256"] = Value::Null;
    request["working_sha256"] = json!("empty");
    request["write_key_id"] = json!("example");
    let fail = |point| {
        if point == Boundary::Pointer {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert!(command(4, &request, Some(&fail)).is_err());
    let pending = {
        let owner = WorkingFiles::open(&dest.0).unwrap();
        let guard = owner.try_edit().unwrap();
        let state = Transaction::new(&guard, LIMITS).inspect().unwrap().state;
        assert!(state.journal.is_some());
        state.desired
    };
    let state_bytes = fs::read(dest.0.join("state.json")).unwrap();
    let record_path = dest.0.join("maintenance.json");
    let good_bytes = fs::read(&record_path).unwrap();
    let good: Value = serde_json::from_slice(&good_bytes).unwrap();
    assert_eq!(serialize_receipt_fixture(&good).unwrap(), good_bytes);

    // A restart must use a receipt that still describes its own published
    // selector, immutable artifacts, and working-tree transition.
    let different_digest = "fe".repeat(32);
    let reject = |edited: Value, context: &str| {
        let edited = serialize_receipt_fixture(&edited).expect("well-formed pending record");
        dest.put("maintenance.json", &edited);
        assert_eq!(
            command(1, &request, None).unwrap()["maintenance"]["status"],
            "invalid",
            "{context}"
        );
        assert!(command(4, &request, None).is_err(), "{context}");
        assert_eq!(fs::read(dest.0.join("state.json")).unwrap(), state_bytes);
        assert_eq!(fs::read(&record_path).unwrap(), edited);
    };
    let reject_field = |pointer: &str, replacement: Value, context: &str| {
        let mut edited = good.clone();
        let field = edited.pointer_mut(pointer).unwrap();
        assert_ne!(*field, replacement, "the fixture must change {context}");
        *field = replacement;
        reject(edited, context);
    };
    for (pointer, replacement) in [
        (
            "/pending/restore/journal/path",
            json!("journals/550e8400-e29b-41d4-a716-446655440000.json"),
        ),
        (
            "/pending/restore/manifest/path",
            json!("manifests/unrelated.json"),
        ),
        ("/request/restore/observed", json!(different_digest)),
        ("/request/restore/source", json!("")),
        ("/request/restore/source", json!("a".repeat(4097))),
        ("/working/digest", json!(different_digest)),
        (
            "/pending/restore/target_working/digest",
            json!(different_digest),
        ),
        ("/pending/restore/target_working/directories", json!([])),
    ] {
        reject_field(pointer, replacement, pointer);
    }

    let embedded = |pointer: &str| -> Value {
        serde_json::from_str(good.pointer(pointer).unwrap().as_str().unwrap()).unwrap()
    };
    let pending_document = "/pending/restore/pending_state";
    let journal = "/pending/restore/journal/bytes";
    let manifest = "/pending/restore/manifest/bytes";
    // The embedded objects must describe the same transition. Legacy notes,
    // different owners, or a different journal cannot be replayed as this one.
    for (pointer, key, replacement) in [
        (pending_document, "former_note", json!("pending pointer")),
        (manifest, "former_note", json!("manifest")),
        (journal, "former_note", json!("journal")),
        (pending_document, "retained_recovery", json!([])),
        (
            journal,
            "store_uuid",
            json!("550e8400-e29b-41d4-a716-446655440000"),
        ),
        (journal, "prior_state_sha256", json!(different_digest)),
        (journal, "id", json!("550e8400-e29b-41d4-a716-446655440000")),
    ] {
        let mut document = embedded(pointer);
        assert_ne!(document[key], replacement);
        document[key] = replacement;
        reject_field(
            pointer,
            json!(document.to_string()),
            &format!("{pointer}/{key}"),
        );
    }
    // Even a semantically identical export has different immutable bytes.
    for pointer in [journal, manifest] {
        let bytes = serde_json::to_string_pretty(&embedded(pointer)).unwrap();
        reject_field(pointer, json!(bytes), &format!("{pointer} formatting"));
    }

    // A matching digest still requires the embedded documents to agree on identity.
    let sha256 = |bytes: &str| {
        Value::String(
            hash(bytes.as_bytes())
                .as_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        )
    };
    for (manifest_field, context) in [
        (None, "journal desired revision"),
        (Some("id"), "manifest identity"),
        (Some("revision"), "manifest revision"),
    ] {
        let mut edited = good.clone();
        let mut pending = embedded(pending_document);
        let mut journal_document = embedded(journal);
        if let Some(field) = manifest_field {
            let mut manifest_document = embedded(manifest);
            manifest_document[field] = json!("different-revision");
            let bytes = manifest_document.to_string();
            let digest = sha256(&bytes);
            *edited.pointer_mut(manifest).unwrap() = Value::String(bytes);
            let mut final_state = embedded("/final_state");
            for document in [&mut final_state, &mut pending, &mut journal_document] {
                document["desired"]["sha256"] = digest.clone();
            }
            edited["final_state"] = Value::String(final_state.to_string());
        } else {
            journal_document["desired"]["revision"] = json!("different-revision");
        }
        let bytes = journal_document.to_string();
        pending["publication_journal"]["sha256"] = sha256(&bytes);
        *edited.pointer_mut(journal).unwrap() = Value::String(bytes);
        *edited.pointer_mut(pending_document).unwrap() = Value::String(pending.to_string());
        reject(edited, context);
    }

    dest.put("maintenance.json", &good_bytes);

    let resumed = command(4, &request, None);
    assert!(
        resumed.is_ok(),
        "fresh restore rejected its own already-published revision"
    );
    let owner = WorkingFiles::open(&dest.0).unwrap();
    let state = fix1_capture(&owner);
    assert_eq!(state.state().desired, pending);
    assert!(state.state().journal.is_none());
    assert_eq!(
        resumed.unwrap()["revision"],
        json!(pending.revision.as_str())
    );
}

fn fix3_retain_request() -> (Fixture, Value, ManifestRef) {
    let (fixture, store) = fix1_public("retained");
    let reference = {
        let guard = store.try_edit().unwrap();
        crate::configuration_transaction::tests::maintenance::fix1_orphan(&guard, "pinned")
    };
    drop(store);
    let mut request = fix3_request(&fixture);
    request["expected_state_sha256"] = command(1, &request, None).unwrap()["state_sha256"].clone();
    request["write_key_id"] = json!("example");
    request["retained_recovery"] = json!([{"manifest":reference.manifest.as_str(),"revision":reference.revision.as_str(),
        "sha256":reference.sha256.as_bytes().iter().map(|b|format!("{b:02x}")).collect::<String>()}]);
    (fixture, request, reference)
}

#[test]
fn inspect_keeps_pending_retain_identifiable_when_store_files_are_unavailable() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::inspect_keeps_pending_retain_identifiable_when_store_files_are_unavailable",
    ) {
        return;
    }
    let (fixture, request, _) = fix3_retain_request();
    let inspect = || command(1, &fix3_request(&fixture), None);
    let before = inspect().unwrap();
    for pending in [false, true] {
        if pending {
            let interrupt = |point| {
                if point == Boundary::IntentRename {
                    Err(TransactionError::StorageFault)
                } else {
                    Ok(())
                }
            };
            assert_eq!(
                command(6, &request, Some(&interrupt)),
                Err(MaintenanceError::DurabilityUnknown)
            );
        }
        let baseline = inspect().unwrap();
        assert_eq!(
            baseline["maintenance"]["status"],
            if pending { "pending" } else { "none" }
        );
        assert_eq!(baseline["state_sha256"], before["state_sha256"]);
        for directory in ["manifests", "working"] {
            let path = fixture.0.join(directory);
            let held = fixture.0.join("temporarily-offline");
            fs::rename(&path, &held).unwrap();
            let result = inspect();
            fs::rename(&held, &path).unwrap();
            if pending {
                let partial = result.unwrap();
                assert_eq!(partial["maintenance"], baseline["maintenance"]);
                if directory == "manifests" {
                    assert_eq!(partial["status"], "unavailable");
                    assert!(partial.get("state_sha256").is_none());
                    assert_eq!(partial["working_sha256"], before["working_sha256"]);
                } else {
                    assert_eq!(partial["status"], "complete");
                    assert_eq!(partial["state_sha256"], before["state_sha256"]);
                    assert!(partial.get("working_sha256").is_none());
                }
            } else {
                assert_eq!(result, Err(MaintenanceError::InvalidGraph));
            }
            assert_eq!(inspect().unwrap(), baseline);
        }
    }
    let metadata = "working/site/metadata.json";
    let original = fs::read(fixture.0.join(metadata)).unwrap();
    let (_, edited) = prepared("offline-name");
    let pending = inspect().unwrap();
    fixture.put(metadata, &edited);
    assert_eq!(
        command(6, &request, None),
        Err(MaintenanceError::ExternalEdit)
    );
    assert_eq!(fs::read(fixture.0.join(metadata)).unwrap(), edited);
    fixture.put(metadata, &original);
    assert_eq!(inspect().unwrap(), pending);

    // An empty directory changes the reserved inventory but leaves the file digest intact.
    let ports = fixture.0.join("working/ports");
    fs::DirBuilder::new().mode(0o700).create(&ports).unwrap();
    assert_eq!(
        inspect().unwrap()["working_sha256"],
        pending["working_sha256"]
    );
    assert_eq!(command(6, &request, None), Err(MaintenanceError::Conflict));
    assert!(ports.is_dir());
    fs::remove_dir(&ports).unwrap();
    assert_eq!(inspect().unwrap(), pending);

    let retained = command(6, &request, None).unwrap();
    let completed = inspect().unwrap();
    assert_eq!(completed["maintenance"]["status"], "completed");
    assert_eq!(completed["state_sha256"], retained["state_sha256"]);
    assert_eq!(completed["working_sha256"], before["working_sha256"]);
}

#[test]
fn retain_resumes_before_pin_selection() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::retain_resumes_before_pin_selection",
    ) {
        return;
    }
    let (fixture, request, reference) = fix3_retain_request();
    let capture = || fix1_capture(&WorkingFiles::open(&fixture.0).unwrap());
    let mut expected = capture().state().clone();
    let fail = |point| {
        if point == Boundary::IntentRename {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        command(6, &request, Some(&fail)),
        Err(MaintenanceError::DurabilityUnknown)
    );
    let pending = command(1, &fix3_request(&fixture), None).unwrap();
    assert_eq!(pending["maintenance"]["status"], "pending");
    assert_eq!(pending["state_sha256"], request["expected_state_sha256"]);

    let state = fs::read(fixture.0.join("state.json")).unwrap();
    let reservation = fs::read(fixture.0.join("maintenance.json")).unwrap();
    let record: Value = serde_json::from_slice(&reservation).unwrap();
    let pin = record["request"]["retain"]["pins"][0].clone();
    let limit = rpt_advanced_core::config::resources::state::MAX_RETAINED_RECOVERY;
    for count in [2, limit + 1] {
        let mut invalid = record.clone();
        invalid["request"]["retain"]["pins"] = json!(vec![pin.clone(); count]);
        let bytes = serialize_receipt_fixture(&invalid).unwrap();
        fixture.put("maintenance.json", &bytes);
        let inspection = command(1, &fix3_request(&fixture), None).unwrap();
        assert_eq!(inspection["maintenance"]["status"], "invalid");
        assert!(command(6, &request, None).is_err());
        assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), state);
        assert_eq!(fs::read(fixture.0.join("maintenance.json")).unwrap(), bytes);
    }
    fixture.put("maintenance.json", &reservation);

    let resumed = command(6, &request, None).unwrap();
    expected.retained_recovery = vec![reference];
    assert_eq!(capture().state(), &expected);
    let completed = command(1, &fix3_request(&fixture), None).unwrap();
    assert_eq!(completed["maintenance"]["status"], "completed");
    assert_eq!(completed["state_sha256"], resumed["state_sha256"]);
    assert_eq!(command(6, &request, None).unwrap(), resumed);
    // Both operations must still own their original selection after an intent-only crash.
    let mut rotate = fix3_request(&fixture);
    rotate["write_key_id"] = json!("example");
    rotate["new_key_id"] = json!("alternate");
    let mut forget = fix3_request(&fixture);
    forget["write_key_id"] = json!("alternate");
    forget["retained_recovery"] = json!([]);
    for (operation, mut next) in [(5, rotate), (6, forget)] {
        let inspect = command(1, &next, None).unwrap();
        next["expected_state_sha256"] = inspect["state_sha256"].clone();
        let selected_path = fixture.0.join("state.json");
        let intent_path = fixture.0.join("maintenance.json");
        let approved = fs::read(&selected_path).unwrap();
        assert_ne!(approved, state);
        assert_eq!(
            command(operation, &next, Some(&fail)),
            Err(MaintenanceError::DurabilityUnknown)
        );
        let intent = fs::read(&intent_path).unwrap();
        fixture.put("state.json", &state);
        assert_eq!(
            command(operation, &next, None),
            Err(MaintenanceError::Conflict)
        );
        assert_eq!(fs::read(&selected_path).unwrap(), state);
        assert_eq!(fs::read(&intent_path).unwrap(), intent);
        fixture.put("state.json", &approved);
        let completed = command(operation, &next, None).unwrap();
        assert_eq!(command(operation, &next, None).unwrap(), completed);
    }
    assert!(capture().state().retained_recovery.is_empty());
}

#[test]
fn fix3_retain_resumes_its_own_visible_pin_selection() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix3_retain_resumes_its_own_visible_pin_selection",
    ) {
        return;
    }
    let (fixture, request, _) = fix3_retain_request();
    let mut repeated = request.clone();
    let pin = request["retained_recovery"][0].clone();
    repeated["retained_recovery"] = json!([pin, pin]);
    let fail = |point| {
        if point == Boundary::FinalSync {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        command(6, &repeated, Some(&fail)),
        Err(MaintenanceError::DurabilityUnknown)
    );
    let observed = command(1, &fix3_request(&fixture), None).unwrap()["state_sha256"].clone();
    let resumed = command(6, &request, None);
    assert!(
        resumed.is_ok(),
        "fresh retain rejected its own already-visible pin selection"
    );
    let resumed = resumed.unwrap();
    assert_eq!(resumed["state_sha256"], observed);
    assert_eq!(command(6, &repeated, None).unwrap(), resumed);
}

#[test]
fn retain_rechecks_a_completed_receipt_that_becomes_visible() {
    use std::os::unix::fs::MetadataExt;

    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "retain_rechecks_a_completed_receipt_that_becomes_visible"
    )) {
        return;
    }
    let (fixture, mut request, _) = fix3_retain_request();
    request["retained_recovery"] = json!([]);
    let state_path = fixture.0.join("state.json");
    let working_path = fixture.0.join("working/site/metadata.json");
    let receipt_path = fixture.0.join("maintenance.json");
    let parked_path = fixture.0.join("parked-receipt.json");
    let selected = fs::read(&state_path).unwrap();
    let working = fs::read(&working_path).unwrap();
    let completed = command(6, &request, None).unwrap();
    assert_eq!(fs::read(&state_path).unwrap(), selected);
    let receipt = fs::read(&receipt_path).unwrap();
    let inode = fs::metadata(&receipt_path).unwrap().ino();

    // The initial replay lookup misses the receipt. The guarded reservation
    // must honor the same completed request once its original receipt returns.
    fs::rename(&receipt_path, &parked_path).unwrap();
    let restored = std::cell::Cell::new(false);
    let restore_receipt = |point| {
        if point == Boundary::MaintenanceWorkingInspected && !restored.replace(true) {
            fs::rename(&parked_path, &receipt_path).unwrap();
        }
        Ok(())
    };
    assert_eq!(command(6, &request, Some(&restore_receipt)), Ok(completed));
    assert!(restored.get());
    assert_eq!(fs::read(&state_path).unwrap(), selected);
    assert_eq!(fs::read(&working_path).unwrap(), working);
    assert_eq!(fs::read(&receipt_path).unwrap(), receipt);
    assert_eq!(fs::metadata(&receipt_path).unwrap().ino(), inode);
}

#[test]
fn fix3_reservation_fsync_conflict_and_completion_receipt_survive_reopen() {
    if spawn_isolated_maintenance_test(
        "configuration_transaction::tests::private::maintenance::fix3_reservation_fsync_conflict_and_completion_receipt_survive_reopen",
    ) {
        return;
    }
    let (f, store) = fix1_public("selected");
    {
        let g = store.try_edit().unwrap();
        crate::configuration_transaction::tests::maintenance::fix1_orphan(&g, "orphan");
    }
    drop(store);
    let mut req = fix3_request(&f);
    req["expected_state_sha256"] = command(1, &req, None).unwrap()["state_sha256"].clone();
    let state = fs::read(f.0.join("state.json")).unwrap();
    let path = f.0.join("manifests/orphan.json");
    let original = fs::read(&path).unwrap();
    let fail = |point| {
        if point == Boundary::IntentRename {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        command(2, &req, Some(&fail)),
        Err(MaintenanceError::DurabilityUnknown)
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read(f.0.join("state.json")).unwrap(), state);
    let pending = fs::read(f.0.join("maintenance.json")).unwrap();
    assert_eq!(
        command(1, &req, None).unwrap()["maintenance"]["status"],
        "pending"
    );
    let mut conflict = req.clone();
    conflict["expected_state_sha256"] = json!("0".repeat(64));
    assert_eq!(command(2, &conflict, None), Err(MaintenanceError::Conflict));
    let barrier = |point| {
        if point == Boundary::IntentBarrier {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        command(2, &req, Some(&barrier)),
        Err(MaintenanceError::DurabilityUnknown)
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    let owner = WorkingFiles::open(&f.0).unwrap();
    {
        let guard = owner.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        assert_eq!(
            tx.ordinary_writer_admission(STORE.parse().unwrap()),
            Err(TransactionError::Conflict)
        );
        assert!(tx.ordinary_writer_admission(SITE.parse().unwrap()).is_err());
    }
    drop(owner);
    f.put("manifests/orphan.json", b"{}");
    assert!(command(2, &req, None).is_err());
    assert_eq!(fs::read(f.0.join("maintenance.json")).unwrap(), pending);
    // A valid archive at the same paths still cannot replace the reserved bytes.
    let manifest = serde_json::from_slice::<Value>(&original).unwrap();
    let reserialized = serde_json::to_vec_pretty(&manifest).unwrap();
    assert_ne!(reserialized, original);
    f.put("manifests/orphan.json", &reserialized);
    assert_eq!(command(2, &req, None), Err(MaintenanceError::Conflict));
    assert_eq!(fs::read(&path).unwrap(), reserialized);
    assert_eq!(fs::read(f.0.join("maintenance.json")).unwrap(), pending);
    assert_eq!(fs::read(f.0.join("state.json")).unwrap(), state);
    f.put("manifests/orphan.json", &original);
    let lost_ack = |point| {
        if point == Boundary::ReceiptRename {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        command(2, &req, Some(&lost_ack)),
        Err(MaintenanceError::DurabilityUnknown)
    );
    let receipt = fs::read(f.0.join("maintenance.json")).unwrap();
    assert_eq!(
        command(1, &req, None).unwrap()["maintenance"]["status"],
        "completed"
    );
    assert_eq!(command(2, &req, None).unwrap()["removed"], json!(3));
    assert_eq!(fs::read(f.0.join("maintenance.json")).unwrap(), receipt);
    assert!(!path.exists());
}

#[test]
fn fix3_completed_ordinary_and_stale_exact_retry_use_distinct_state_checks() {
    let (f, store) = fix1_public("before");
    drop(store);
    let mut req = fix3_request(&f);
    req["expected_state_sha256"] = command(1, &req, None).unwrap()["state_sha256"].clone();
    command(2, &req, None).unwrap();
    let before = fs::read(f.0.join("maintenance.json")).unwrap();
    let owner = WorkingFiles::open(&f.0)
        .unwrap()
        .with_identity(STORE.parse().unwrap());
    let lease = owner.try_writer_lease().unwrap();
    {
        let g = owner.try_edit().unwrap();
        g.check_writer_lease(&lease).unwrap();
        let tx = Transaction::new(&g, LIMITS);
        tx.ordinary_writer_admission(STORE.parse().unwrap())
            .unwrap();
        let (manifest, bytes) = prepared("later");
        tx.commit(
            Admission::Save {
                state: tx.inspect().unwrap().digest,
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
        tx.ordinary_writer_admission(STORE.parse().unwrap())
            .unwrap();
    }
    drop(lease);
    assert_eq!(command(2, &req, None), Err(MaintenanceError::Conflict));
    assert_eq!(fs::read(f.0.join("maintenance.json")).unwrap(), before);
}

#[test]
fn fix3_encoded_record_cap_and_unknown_metadata_stop_before_effects() {
    let (f, owner) = fix1_public("cap");
    let raw_state = fs::read(f.0.join("state.json")).unwrap();
    {
        let g = owner.try_edit().unwrap();
        crate::configuration_transaction::tests::maintenance::fix1_orphan(&g, "orphan");
        let total = g
            .discover_artifacts(LIMITS)
            .unwrap()
            .iter()
            .map(|p| fs::metadata(f.0.join(p)).unwrap().len())
            .sum::<u64>()
            + raw_state.len() as u64;
        let limits = CaptureLimits {
            max_total_bytes: total,
            ..LIMITS
        };
        let m = Maintenance::new(&g, STORE.parse().unwrap(), limits);
        let lease = owner.provisioning_writer_lease().unwrap();
        let plan = m.plan_gc(lease).unwrap();
        assert_eq!(m.collect(lease, &plan), Err(MaintenanceError::Limits));
        assert!(!f.0.join("maintenance.json").exists());
    }
    drop(owner);
    f.put("maintenance.json", br#"{"version":77,"unsupported":true}"#);
    let mut req = fix3_request(&f);
    let inspect = command(1, &req, None).unwrap();
    assert_eq!(inspect["maintenance"]["status"], "invalid");
    req["expected_state_sha256"] = inspect["state_sha256"].clone();
    assert!(command(2, &req, None).is_err());
    assert_eq!(fs::read(f.0.join("state.json")).unwrap(), raw_state);
    assert!(f.0.join("manifests/orphan.json").exists());
}

#[test]
fn corrupted_completed_receipts_leave_the_selected_store_untouched() {
    let (fixture, owner) = fix1_public("selected");
    let state_bytes = fs::read(fixture.0.join("state.json")).unwrap();
    let selected = fix1_capture(&owner);
    drop(owner);

    let mut request = fix3_request(&fixture);
    request["expected_state_sha256"] = command(1, &request, None).unwrap()["state_sha256"].clone();
    let completed = command(2, &request, None).unwrap();
    let record_path = fixture.0.join("maintenance.json");
    let good_bytes = fs::read(&record_path).unwrap();
    let good: Value = serde_json::from_slice(&good_bytes).unwrap();
    assert_eq!(serialize_receipt_fixture(&good).unwrap(), good_bytes);
    let survivor = good["gc"]["survivors"].as_array().unwrap()[0].clone();

    // Each edit models a single inconsistent or over-limit durable receipt.
    for (field, replacement) in [
        ("/version", json!(2)),
        ("/store", json!("550e8400-e29b-41d4-a716-446655440000")),
        ("/bounds/file_bytes", json!(1)),
        ("/bounds/path_bytes", json!(1)),
        ("/gc/removed", json!(usize::MAX)),
        ("/gc/survivors", json!([survivor, survivor])),
        ("/gc", Value::Null),
        ("/working/directories", json!("wrong type")),
        ("/working/directories", json!(vec!["working/site"; 8193])),
        ("/pending", json!("retain")),
    ] {
        let mut edited = good.clone();
        *edited.pointer_mut(field).unwrap() = replacement;
        let edited = if field == "/working/directories" {
            // Invalid collection shapes must fail the decoder, before record validation.
            assert!(serialize_receipt_fixture(&edited).is_none());
            serde_json::to_vec(&edited).unwrap()
        } else {
            serialize_receipt_fixture(&edited).expect("well-formed completed record")
        };
        fixture.put("maintenance.json", &edited);
        let inspection = command(1, &request, None).unwrap();
        assert_eq!(inspection["maintenance"]["status"], "invalid", "{field}");
        assert!(command(2, &request, None).is_err(), "{field}");
        assert_eq!(fs::read(&record_path).unwrap(), edited, "{field}");
        assert_eq!(
            fs::read(fixture.0.join("state.json")).unwrap(),
            state_bytes,
            "{field}"
        );
        for (path, bytes) in selected.artifacts() {
            assert_eq!(fs::read(fixture.0.join(path)).unwrap(), bytes, "{field}");
        }
    }
    fixture.put("maintenance.json", &good_bytes);
    assert_eq!(command(2, &request, None).unwrap(), completed);
}

#[test]
fn fix3_restore_source_is_required_only_before_original_selector_publication() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix3_restore_source_is_required_only_before_original_selector_publication",
    ) {
        return;
    }
    for boundary in [
        Boundary::IntentBarrier,
        Boundary::Manifest,
        Boundary::Working,
        Boundary::Clean,
    ] {
        let (src, owner) = fix1_public("source");
        drop(owner);
        let (dst, owner) = Fixture::new();
        drop(owner);
        let mut req = fix3_request(&dst);
        req["other_root"] = json!(src.0);
        req["expected_state_sha256"] = Value::Null;
        req["working_sha256"] = json!("empty");
        req["write_key_id"] = json!("example");
        let fault = |p| {
            if p == boundary {
                Err(TransactionError::StorageFault)
            } else {
                Ok(())
            }
        };
        assert!(command(4, &req, Some(&fault)).is_err(), "{boundary:?}");
        let pending = fs::read(dst.0.join("maintenance.json")).unwrap();
        if boundary == Boundary::IntentBarrier {
            let owner = WorkingFiles::open(&dst.0).unwrap();
            let guard = owner.try_edit().unwrap();
            let store = STORE.parse().unwrap();
            for (limits, expected) in [
                (
                    CaptureLimits {
                        max_paths: 0,
                        ..LIMITS
                    },
                    TransactionError::StorageFault,
                ),
                (LIMITS, TransactionError::Conflict),
            ] {
                assert_eq!(
                    Transaction::new(&guard, limits).ordinary_writer_admission(store),
                    Err(expected)
                );
                assert_eq!(fs::read(dst.0.join("maintenance.json")).unwrap(), pending);
            }
        }
        assert_eq!(
            command(1, &req, None).unwrap()["maintenance"]["status"],
            "pending"
        );
        fs::rename(src.0.join("state.json"), src.0.join("held-state.json")).unwrap();
        if matches!(boundary, Boundary::IntentBarrier | Boundary::Manifest) {
            assert!(command(4, &req, None).is_err());
            assert_eq!(fs::read(dst.0.join("maintenance.json")).unwrap(), pending);
            fs::rename(src.0.join("held-state.json"), src.0.join("state.json")).unwrap();
        }
        let result = command(4, &req, None).unwrap();
        assert_eq!(command(4, &req, None).unwrap(), result);
        assert_eq!(
            command(1, &req, None).unwrap()["maintenance"]["status"],
            "completed"
        );
    }
}

#[test]
fn interrupted_restore_rejects_a_replaced_backup_and_keeps_the_confirmed_revision() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::interrupted_restore_rejects_a_replaced_backup_and_keeps_the_confirmed_revision",
    ) {
        return;
    }
    let (backups, _) = Fixture::new();
    let source = backups.0.join("restore-source");
    let replacement = backups.0.join("replacement");
    for (revision, path) in [
        ("backup-original", &source),
        ("backup-replacement", &replacement),
    ] {
        let (fixture, owner) = fix1_public(revision);
        drop(owner);
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        let mut request = fix3_request(&fixture);
        request["other_root"] = json!(path);
        command(3, &request, None).unwrap();
    }

    let (destination, owner) = fix1_public("confirmed");
    let lkg = fix1_capture(&owner).state().last_known_good.clone();
    assert!(lkg.is_some());
    drop(owner);
    let mut request = fix3_request(&destination);
    let selected = command(1, &request, None).unwrap();
    request["other_root"] = json!(&source);
    request["expected_state_sha256"] = selected["state_sha256"].clone();
    request["working_sha256"] = selected["working_sha256"].clone();
    request["write_key_id"] = json!("example");
    let read = |name: &str| fs::read(destination.0.join(name)).unwrap();
    let selector = read("state.json");
    let working = read("working/site/metadata.json");
    let interrupt = |boundary| {
        let fault = |point| {
            if point == boundary {
                Err(TransactionError::DurabilityUnknown)
            } else {
                Ok(())
            }
        };
        assert_eq!(
            command(4, &request, Some(&fault)),
            Err(MaintenanceError::DurabilityUnknown),
            "{boundary:?}"
        );
    };

    interrupt(Boundary::Manifest);
    let receipt = read("maintenance.json");
    {
        let destination_store = WorkingFiles::open(&destination.0).unwrap();
        let _editing = destination_store.try_edit().unwrap();
        assert_eq!(command(4, &request, None), Err(MaintenanceError::Conflict));
        assert!(destination_store.try_writer_lease().is_ok());
        assert_eq!(read("maintenance.json"), receipt);
        assert_eq!(read("state.json"), selector);
        assert_eq!(read("working/site/metadata.json"), working);
    }
    assert_eq!(read("state.json"), selector);
    assert_eq!(
        command(1, &request, None).unwrap()["maintenance"]["status"],
        "pending"
    );
    let saved = backups.0.join("original");
    fs::rename(&source, &saved).unwrap();
    fs::rename(&replacement, &source).unwrap();
    assert_eq!(command(4, &request, None), Err(MaintenanceError::Conflict));
    assert_eq!(read("state.json"), selector);
    assert_eq!(read("maintenance.json"), receipt);
    assert_eq!(read("working/site/metadata.json"), working);
    assert!(
        !destination
            .0
            .join("manifests/backup-replacement.json")
            .exists()
    );

    fs::rename(&source, &replacement).unwrap();
    fs::rename(&saved, &source).unwrap();

    // Before the selector switches, retry must still recognize the approved destination.
    let metadata = "working/site/metadata.json";
    let edited = prepared("edited-offline").1;
    destination.put(metadata, &edited);
    assert_eq!(
        command(4, &request, None),
        Err(MaintenanceError::ExternalEdit)
    );
    assert_eq!(read(metadata), edited);
    assert_eq!(read("maintenance.json"), receipt);
    assert_eq!(read("state.json"), selector);
    destination.put(metadata, &working);

    let directory = destination.0.join("working/ports");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    assert_eq!(command(4, &request, None), Err(MaintenanceError::Conflict));
    assert!(directory.is_dir());
    assert_eq!(read(metadata), working);
    assert_eq!(read("maintenance.json"), receipt);
    assert_eq!(read("state.json"), selector);
    fs::remove_dir(&directory).unwrap();

    interrupt(Boundary::Pointer);
    let published = StatePointer::decode(&read("state.json")).unwrap().value;
    assert!(published.journal.is_some());
    assert_eq!(published.last_known_good, lkg);
    assert_eq!(read("maintenance.json"), receipt);

    fs::rename(&source, &saved).unwrap();
    let complete = command(4, &request, None).unwrap();
    assert_eq!(
        complete["revision"],
        json!(published.desired.revision.as_str())
    );
    assert_eq!(
        read("working/site/metadata.json"),
        prepared("backup-original").1
    );
    assert_eq!(command(4, &request, None).unwrap(), complete);
    let complete_receipt = read("maintenance.json");
    let completed = read("state.json");

    // A completed receipt still attests to the selected working bytes on retry.
    let restored_working = read(metadata);
    destination.put(metadata, &edited);
    assert_eq!(
        command(4, &request, None),
        Err(MaintenanceError::ExternalEdit)
    );
    assert_eq!(read(metadata), edited);
    assert_eq!(read("state.json"), completed);
    assert_eq!(read("maintenance.json"), complete_receipt);

    destination.put(metadata, &restored_working);
    assert_eq!(command(4, &request, None).unwrap(), complete);
    assert_eq!(read(metadata), restored_working);
    assert_eq!(read("state.json"), completed);
    assert_eq!(read("maintenance.json"), complete_receipt);

    // An editor can save working JSON while the completed restore is being checked.
    let save_during_inspection = |point| {
        if point == Boundary::MaintenanceWorkingInspected {
            destination.put(metadata, &edited);
        }
        Ok(())
    };
    assert_eq!(
        command(4, &request, Some(&save_during_inspection)),
        Err(MaintenanceError::Conflict)
    );
    assert_eq!(read(metadata), edited);
    assert_eq!(read("state.json"), completed);
    assert_eq!(read("maintenance.json"), complete_receipt);
    destination.put(metadata, &restored_working);
    assert_eq!(command(4, &request, None).unwrap(), complete);

    {
        let owner = WorkingFiles::open(&destination.0).unwrap();
        let guard = owner.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        let clean = tx.inspect().unwrap();
        assert!(clean.state.journal.is_none());
        assert_eq!(clean.state.last_known_good, lkg);
        tx.record_activation(&clean, Activation::Confirmed).unwrap();
    }
    let later = read("state.json");
    assert_ne!(completed, later);
    assert_eq!(command(4, &request, None), Err(MaintenanceError::Conflict));
    assert_eq!(read("state.json"), later);
    assert_eq!(read("maintenance.json"), complete_receipt);
}

#[test]
fn fix3_rotation_pointer_recovery_reauthenticates_delivered_keys() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix3_rotation_pointer_recovery_reauthenticates_delivered_keys",
    ) {
        return;
    }
    let (f, store) = fix1_private();
    drop(store);
    let mut req = fix3_request(&f);
    req["expected_state_sha256"] = command(1, &req, None).unwrap()["state_sha256"].clone();
    req["write_key_id"] = json!("example");
    req["new_key_id"] = json!("alternate");
    let fail = |p| {
        if p == Boundary::Pointer {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert!(command(5, &req, Some(&fail)).is_err());
    let raw = fs::read(f.0.join("maintenance.json")).unwrap();
    let decoded = String::from_utf8(raw.clone()).unwrap();
    assert!(!decoded.contains("synthetic"));
    assert!(!raw.windows(32).any(|v| v == [9; 32] || v == [3; 32]));
    let selected = fs::read(f.0.join("state.json")).unwrap();
    let mut record: Value = serde_json::from_str(&decoded).unwrap();
    let same_key = record["request"]["rotate"]["old_key"].clone();
    record["request"]["rotate"]["new_key"] = same_key;
    let invalid = serialize_receipt_fixture(&record).unwrap();
    f.put("maintenance.json", &invalid);
    let inspection = command(1, &fix3_request(&f), None).unwrap();
    assert_eq!(inspection["maintenance"]["status"], "invalid");
    assert!(command(5, &req, None).is_err());
    assert_eq!(fs::read(f.0.join("state.json")).unwrap(), selected);
    assert_eq!(fs::read(f.0.join("maintenance.json")).unwrap(), invalid);
    f.put("maintenance.json", &raw);

    let path = std::path::PathBuf::from(std::env::var_os("CREDENTIALS_DIRECTORY").unwrap())
        .join("rpt-advanced.aead.alternate");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&path, [8; 32]).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(command(5, &req, None).is_err());
    assert_eq!(fs::read(f.0.join("maintenance.json")).unwrap(), raw);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&path, [3; 32]).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let resumed = command(5, &req, None).unwrap();
    assert_eq!(command(5, &req, None).unwrap(), resumed);
}

fn fix4_restore_request(source: &Fixture, destination: &std::path::Path) -> Value {
    json!({"store_root":destination, "store_uuid":STORE, "other_root":source.0,
        "expected_state_sha256":null, "working_sha256":"empty", "write_key_id":"example"})
}

#[test]
fn restore_rejects_a_replayed_journal_colliding_with_its_source() {
    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "restore_rejects_a_replayed_journal_colliding_with_its_source"
    )) {
        return;
    }
    let (source, owner) = fix1_public("restore-source");
    let journal = {
        let guard = owner.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        commit_account(&tx, "source-pending", None, &[]).unwrap();
        tx.inspect().unwrap().journal.unwrap()
    };
    drop(owner);
    let source_selector = fs::read(source.0.join("state.json")).unwrap();
    let (destination, owner) = Fixture::new();
    drop(owner);
    let request = fix4_restore_request(&source, &destination.0);
    let stop = |point| {
        if point == Boundary::IntentRename {
            Err(TransactionError::DurabilityUnknown)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        command(4, &request, Some(&stop)),
        Err(MaintenanceError::DurabilityUnknown)
    );
    let receipt_path = destination.0.join("maintenance.json");
    let original = fs::read(&receipt_path).unwrap();
    let mut record: Value = serde_json::from_slice(&original).unwrap();
    let work = &mut record["pending"]["restore"];
    let mut frozen: Value =
        serde_json::from_str(work["journal"]["bytes"].as_str().unwrap()).unwrap();
    let mut selected: Value =
        serde_json::from_str(work["pending_state"].as_str().unwrap()).unwrap();
    let id = journal.id.to_string();
    frozen["id"] = json!(id);
    let bytes = frozen.to_string();
    let sha256: String = hash(bytes.as_bytes())
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    selected["publication_journal"] = json!({"id": id, "sha256": sha256});
    work["journal"] = json!({"path": format!("journals/{id}.json"), "bytes": bytes});
    work["pending_state"] = Value::String(selected.to_string());
    let changed = serialize_receipt_fixture(&record).unwrap();
    destination.put("maintenance.json", &changed);
    assert_eq!(
        command(1, &fix3_request(&destination), None).unwrap()["maintenance"]["status"],
        "pending"
    );

    assert_eq!(command(4, &request, None), Err(MaintenanceError::Conflict));
    assert_eq!(fs::read(&receipt_path).unwrap(), changed);
    assert_eq!(
        fs::read(source.0.join("state.json")).unwrap(),
        source_selector
    );
    {
        let owner = WorkingFiles::open(&destination.0).unwrap();
        let guard = owner.try_edit().unwrap();
        assert!(guard.read_state(LIMITS.max_file_bytes).unwrap().is_none());
        assert!(guard.discover_artifacts(LIMITS).unwrap().is_empty());
    }
    destination.put("maintenance.json", &original);
    assert_eq!(command(4, &request, None).unwrap()["status"], "complete");
}

#[test]
fn initializer_preserves_an_interrupted_restore_into_an_unselected_store() {
    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "initializer_preserves_an_interrupted_restore_into_an_unselected_store"
    )) {
        return;
    }
    let (source, owner) = fix1_public("backup-site");
    let selected_backup = fix1_capture(&owner).state().desired.clone();
    drop(owner);
    let restored = fs::read(source.0.join("working/site/metadata.json")).unwrap();

    for has_draft in [false, true] {
        let (dest, owner) = Fixture::new();
        let working = dest.0.join("working/site/metadata.json");
        let mut request = fix4_restore_request(&source, &dest.0);
        let draft = has_draft.then(|| prepared("operator-draft").1);
        if let Some(bytes) = &draft {
            dest.put("working/site/metadata.json", bytes);
            let guard = owner.try_edit().unwrap();
            let snapshot = Transaction::new(&guard, LIMITS).inventory().unwrap();
            request["working_sha256"] = json!(
                digest(&snapshot)
                    .as_bytes()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            );
        }
        drop(owner);

        let interrupted = |point| {
            if point == Boundary::Pointer {
                Err(TransactionError::DurabilityUnknown)
            } else {
                Ok(())
            }
        };
        assert_eq!(
            command(4, &request, Some(&interrupted)),
            Err(MaintenanceError::DurabilityUnknown)
        );
        let state = dest.0.join("state.json");
        let selector = fs::read(&state).unwrap();
        let selected = StatePointer::decode(&selector).unwrap().value;
        assert!(selected.journal.is_some() && selected.last_known_good.is_none());
        assert!(selected.retained_recovery.contains(&selected_backup));
        let reservation = fs::read(dest.0.join("maintenance.json")).unwrap();

        let init = json!({"store_root":dest.0, "store_uuid":STORE, "write_key_id":"example"});
        assert_eq!(command(7, &init, None), Err(MaintenanceError::Conflict));
        assert_eq!(fs::read(&state).unwrap(), selector);
        assert_eq!(
            fs::read(dest.0.join("maintenance.json")).unwrap(),
            reservation
        );
        assert_eq!(
            working
                .try_exists()
                .unwrap()
                .then(|| fs::read(&working).unwrap()),
            draft
        );

        let answer = command(4, &request, None).unwrap();
        assert_eq!(answer["status"], "complete");
        assert_eq!(answer["revision"], selected.desired.revision.as_str());
        assert_eq!(fs::read(&working).unwrap(), restored);
    }
}

#[test]
fn fix4_restore_checks_directory_changes_before_resuming_work() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix4_restore_checks_directory_changes_before_resuming_work",
    ) {
        return;
    }
    for present_before in [false, true] {
        let (source, owner) = fix1_public("restore-directories");
        drop(owner);
        let (dest, owner) = Fixture::new();
        drop(owner);
        let directory = dest.0.join("working/ports");
        if present_before {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .unwrap();
        }
        let request = fix4_restore_request(&source, &dest.0);
        let fault = |point| {
            if point == Boundary::Pointer {
                Err(TransactionError::StorageFault)
            } else {
                Ok(())
            }
        };
        assert!(command(4, &request, Some(&fault)).is_err());
        let selector = fs::read(dest.0.join("state.json")).unwrap();
        assert!(
            StatePointer::decode(&selector)
                .unwrap()
                .value
                .journal
                .is_some()
        );
        let reservation = fs::read(dest.0.join("maintenance.json")).unwrap();
        let working = dest.0.join("working/site/metadata.json");
        assert!(!working.exists());
        drop(source);
        if present_before {
            fs::remove_dir(&directory).unwrap();
        } else {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .unwrap();
        }
        assert_eq!(
            command(4, &request, None),
            Err(MaintenanceError::ExternalEdit)
        );
        assert!(
            fs::read(dest.0.join("state.json")).unwrap() == selector && !working.exists(),
            "restore changed the selector or working files before admitting the directory inventory"
        );
        assert_eq!(
            fs::read(dest.0.join("maintenance.json")).unwrap(),
            reservation
        );
        if present_before {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .unwrap();
        } else {
            fs::remove_dir(&directory).unwrap();
        }
        assert_eq!(command(4, &request, None).unwrap()["status"], "complete");
        assert!(working.is_file());
    }
}

#[test]
fn fix4_typed_gc_caps_record_items_before_reserving() {
    let (fixture, owner) = fix1_public("bounded");
    let guard = owner.try_edit().unwrap();
    let lease = owner.provisioning_writer_lease().unwrap();
    let limits = CaptureLimits {
        max_paths: 10_000,
        max_total_bytes: 8 * 1024 * 1024,
        ..LIMITS
    };
    let initial = guard.discover_artifacts(limits).unwrap().len();
    for index in initial..8193 {
        fixture.put(&format!("objects/{SITE}/spare-{index}.json"), b"");
    }
    assert_eq!(guard.discover_artifacts(limits).unwrap().len(), 8193);
    let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), limits);
    let plan = maintenance.plan_gc(lease).unwrap();
    let result = maintenance.collect(lease, &plan);
    assert!(
        result == Err(MaintenanceError::Limits) && !fixture.0.join("maintenance.json").exists(),
        "typed GC published a record exceeding the reader's sequence bound: result={result:?}, receipt={}",
        fixture.0.join("maintenance.json").exists()
    );
    assert_eq!(guard.discover_artifacts(limits).unwrap().len(), 8193);
}

#[test]
fn typed_retain_caps_working_directories_before_reserving() {
    if fix1_keys(concat!(
        "configuration_transaction::tests::private::maintenance::",
        "typed_retain_caps_working_directories_before_reserving"
    )) {
        return;
    }
    let (fixture, owner) = fix1_public("bounded-retention");
    let guard = owner.try_edit().unwrap();
    let lease = owner.provisioning_writer_lease().unwrap();
    let limits = CaptureLimits {
        max_paths: 10_000,
        max_total_bytes: 8 * 1024 * 1024,
        ..LIMITS
    };
    let ports = fixture.0.join("working/ports");
    let mut directory = fs::DirBuilder::new();
    directory
        .mode(0o700)
        .recursive(true)
        .create(&ports)
        .unwrap();
    let tx = Transaction::new(&guard, limits);
    let initial = tx.inventory().unwrap().directories().unwrap().len();
    // The typed caller may set a wider inventory bound than the receipt format.
    let directory_count = 8193;
    for index in 0..(directory_count - initial) {
        directory
            .create(ports.join(format!("42000000-0000-4000-8000-{index:012x}")))
            .unwrap();
    }
    assert_eq!(
        tx.inventory().unwrap().directories().unwrap().len(),
        directory_count
    );
    let history =
        crate::configuration_transaction::tests::maintenance::fix1_orphan(&guard, "saved-history");
    let before = tx.inspect().unwrap();
    assert_eq!(before.status, StartupStatus::Ready);
    let maintenance = Maintenance::new(&guard, STORE.parse().unwrap(), limits);
    let key = KeyId::new("example").unwrap();
    assert_eq!(maintenance.capture().unwrap().digest(), before.digest);
    assert_eq!(
        maintenance.retain(lease, before.digest, &[history], &key),
        Err(MaintenanceError::Limits)
    );
    assert_eq!(tx.inspect().unwrap().digest, before.digest);
    assert!(
        guard
            .read_maintenance(limits.max_total_bytes)
            .unwrap()
            .is_none()
    );
}

#[test]
fn fix4_completed_receipts_check_their_own_request_and_selector() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix4_completed_receipts_check_their_own_request_and_selector",
    ) {
        return;
    }
    let mut observed = Vec::new();
    for operation in [2, 6] {
        let (fixture, owner) = fix1_public("receipt");
        drop(owner);
        let mut request = fix3_request(&fixture);
        let before = command(1, &request, None).unwrap()["state_sha256"].clone();
        request["expected_state_sha256"] = before.clone();
        request["write_key_id"] = json!("example");
        request["retained_recovery"] = json!([]);
        command(operation, &request, None).unwrap();
        assert_eq!(
            command(1, &request, None).unwrap()["maintenance"]["status"],
            "completed"
        );
        let path = fixture.0.join("maintenance.json");
        let raw = fs::read_to_string(&path).unwrap();
        let changed = if operation == 2 {
            raw.replacen(before.as_str().unwrap(), &"0".repeat(64), 1)
        } else {
            let owner = WorkingFiles::open(&fixture.0).unwrap();
            let backup = fix1_capture(&owner);
            let reference = &backup.state().desired;
            let pin = json!({"manifest":reference.manifest.as_str(), "revision":reference.revision.as_str(),
                "sha256":reference.sha256.as_bytes().iter().map(|b|format!("{b:02x}")).collect::<String>()});
            raw.replacen(r#""pins":[]"#, &format!(r#""pins":[{pin}]"#), 1)
        };
        assert_ne!(raw, changed);
        fixture.put("maintenance.json", changed.as_bytes());
        observed.push(command(1, &request, None).unwrap()["maintenance"]["status"].clone());
    }
    assert_eq!(
        observed,
        [json!("invalid"), json!("invalid")],
        "inspection accepted a completed receipt whose request contradicts its own selector"
    );
}

#[test]
fn fix4_restore_authenticates_source_before_first_provisioning() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::fix4_restore_authenticates_source_before_first_provisioning",
    ) {
        return;
    }
    let (source, owner) = fix1_public("backup");
    drop(owner);
    let (parent, _owner) = Fixture::new();
    let dest = parent.0.join("destination");
    fs::DirBuilder::new().mode(0o700).create(&dest).unwrap();
    let mut request = fix4_restore_request(&source, &dest);
    request["store_uuid"] = json!(SITE);
    assert!(command(4, &request, None).is_err());
    assert_eq!(
        fs::read_dir(&dest).unwrap().count(),
        0,
        "restore provisioned the empty destination before authenticating its source UUID"
    );
    request["store_uuid"] = json!(STORE);
    assert_eq!(command(4, &request, None).unwrap()["status"], "complete");
}

#[test]
fn init_reconciles_the_same_revision_after_the_first_pointer() {
    if fix1_keys(
        "configuration_transaction::tests::private::maintenance::init_reconciles_the_same_revision_after_the_first_pointer",
    ) {
        return;
    }
    let (fixture, owner) = Fixture::new();
    drop(owner);
    let mut request = fix3_request(&fixture);
    request["write_key_id"] = json!("example");
    let published = std::cell::Cell::new(false);
    let stop = |point| {
        if point == Boundary::Pointer {
            published.set(true);
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert!(command(7, &request, Some(&stop)).is_err());
    assert!(published.get(), "init did not publish its first selector");
    let before = {
        let owner = WorkingFiles::open(&fixture.0).unwrap();
        let guard = owner.try_edit().unwrap();
        let state = Transaction::new(&guard, LIMITS).inspect().unwrap().state;
        assert!(state.journal.is_some());
        state.desired
    };

    let path = fixture.0.join("state.json");
    let pending = fs::read(&path).unwrap();

    let retired = format!("ports/{JOURNAL}");
    let ports = fixture.0.join("working/ports");
    let existing_ports = ports.is_dir();
    let retired_path = fixture.0.join("working").join(&retired);
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&retired_path)
        .unwrap();
    for (case, status) in [
        ("prune", StartupStatus::Interrupted),
        ("source", StartupStatus::ExternalEdit),
        ("count", StartupStatus::ExternalEdit),
    ] {
        let (replacement, working, artifacts) = {
            let owner = WorkingFiles::open(&fixture.0).unwrap();
            let guard = owner.try_edit().unwrap();
            let tx = Transaction::new(&guard, LIMITS);
            let selected = tx.inspect().unwrap();
            let mut state = selected.state;
            let mut journal = selected.journal.unwrap();
            journal.id = rptadv_peer_support::working_files::transaction::new_identity()
                .unwrap()
                .to_string()
                .parse()
                .unwrap();
            match case {
                "prune" => journal.prune_directories.push(retired.clone()),
                "source" => journal.changes[0].source = Some(hash(&prepared("draft").1)),
                _ => {
                    journal.changes.pop().unwrap();
                }
            }
            let bytes = journal
                .encode(LIMITS.max_paths, LIMITS.max_path_bytes)
                .unwrap();
            let sha256 = guard
                .install_journal(journal.id.uuid(), &bytes, tx.artifact_limits())
                .unwrap();
            state.journal = Some(JournalRef {
                id: journal.id,
                sha256: ContentHash::from_bytes(sha256),
            });
            let replacement = state.encode().unwrap();
            guard
                .replace_state(
                    Some(hash(&pending).as_bytes()),
                    &replacement,
                    LIMITS.max_file_bytes,
                )
                .unwrap();
            let observed = tx.inspect().unwrap();
            assert_eq!(observed.status, status, "{case}");
            assert!(observed.warnings.is_empty(), "{case}");
            assert_eq!(
                observed
                    .journal
                    .unwrap()
                    .encode(LIMITS.max_paths, LIMITS.max_path_bytes)
                    .unwrap(),
                bytes,
                "{case}"
            );
            (
                replacement,
                tx.inventory().unwrap(),
                guard.discover_artifacts(LIMITS).unwrap(),
            )
        };
        assert_eq!(
            command(7, &request, None),
            Err(MaintenanceError::Conflict),
            "{case}"
        );
        let owner = WorkingFiles::open(&fixture.0).unwrap();
        let guard = owner.try_edit().unwrap();
        let actual = Transaction::new(&guard, LIMITS).inventory().unwrap();
        assert_eq!(fs::read(&path).unwrap(), replacement, "{case}");
        assert_eq!(
            guard.discover_artifacts(LIMITS).unwrap(),
            artifacts,
            "{case}"
        );
        assert!(actual.files().eq(working.files()), "{case}");
        assert_eq!(actual.directories(), working.directories(), "{case}");
        guard
            .replace_state(
                Some(hash(&replacement).as_bytes()),
                &pending,
                LIMITS.max_file_bytes,
            )
            .unwrap();
    }
    fs::remove_dir(retired_path).unwrap();
    if !existing_ports {
        fs::remove_dir(ports).unwrap();
    }

    for observed in [Activation::Pending, Activation::RecoveryRequired] {
        let written = std::cell::Cell::new(false);
        let change_after_clean = |point| {
            if point == Boundary::Clean {
                let replacement = if observed == Activation::Pending {
                    pending.clone()
                } else {
                    let clean = StatePointer::decode(&fs::read(&path).unwrap())
                        .unwrap()
                        .value;
                    with_observed_activation(clean, observed).encode().unwrap()
                };
                fixture.put("state.json", &replacement);
                written.set(true);
            }
            Ok(())
        };
        assert_eq!(
            command(7, &request, Some(&change_after_clean)),
            Err(MaintenanceError::Conflict)
        );
        assert!(written.get());
        let actual = StatePointer::decode(&fs::read(&path).unwrap())
            .unwrap()
            .value;
        assert_eq!(actual.desired, before);
        assert_eq!(actual.activation, observed);
        assert_eq!(actual.journal.is_some(), observed == Activation::Pending);
        // Resume only after the operator restores the retained first selector.
        fixture.put("state.json", &pending);
    }

    let alternate = {
        let owner = WorkingFiles::open(&fixture.0).unwrap();
        let guard = owner.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        let selected = tx.inspect().unwrap();
        let mut manifest: Value =
            serde_json::from_slice(selected.desired.manifest_bytes()).unwrap();
        let id = rptadv_peer_support::working_files::transaction::new_identity()
            .unwrap()
            .to_string();
        manifest["id"] = json!(id);
        let bytes = serde_json::to_vec(&manifest).unwrap();
        guard
            .install_immutable(
                &ImmutableTarget::manifest(&id).unwrap(),
                &bytes,
                tx.artifact_limits(),
            )
            .unwrap();
        ManifestRef {
            manifest: id.parse().unwrap(),
            revision: before.revision.clone(),
            sha256: hash(&bytes),
        }
    };
    let select_alternate = |point| {
        if point == Boundary::Clean {
            let mut clean = StatePointer::decode(&fs::read(&path).unwrap())
                .unwrap()
                .value;
            clean.desired = alternate.clone();
            fixture.put("state.json", &clean.encode().unwrap());
        }
        Ok(())
    };
    assert_eq!(
        command(7, &request, Some(&select_alternate)),
        Err(MaintenanceError::Conflict)
    );
    {
        let owner = WorkingFiles::open(&fixture.0).unwrap();
        let guard = owner.try_edit().unwrap();
        let selected = Transaction::new(&guard, LIMITS).inspect().unwrap();
        assert_eq!(selected.state.desired, alternate);
        assert_eq!(selected.state.activation, Activation::Pending);
        assert_eq!(selected.status, StartupStatus::Interrupted);
        assert!(selected.state.journal.is_none());
        assert!(selected.state.clean_working.is_some());
        assert_eq!(selected.state.clean_working, selected.observed_working);
    }
    fixture.put("state.json", &pending);

    let resumed = command(7, &request, None).unwrap();
    assert_eq!(resumed["revision"], before.revision.as_str());
    let owner = WorkingFiles::open(&fixture.0).unwrap();
    let selected = fix1_capture(&owner);
    let state = selected.state();
    assert_eq!(state.desired, before);
    assert!(state.journal.is_none());
    assert_eq!(state.activation, Activation::Pending);
    assert!(state.last_known_good.is_none());
    assert!(state.clean_working.is_some());
}

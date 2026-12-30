use super::*;
use std::os::unix::fs::symlink;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn native_graph_roundtrip_preserves_bytes_but_excludes_keys_and_working_state() {
    let root = Fixture::new();
    let source = root.0.join("backup");
    let store = Uuid::new_v4();
    let object = format!("objects/{}/version.json", Uuid::new_v4());
    let sealed = format!("private/{}/{}.sealed.json", Uuid::new_v4(), Uuid::new_v4());
    let journal = format!("journals/{}.json", Uuid::new_v4());
    let entries = [
        "state.json",
        &object,
        "manifests/selected.json",
        &sealed,
        &journal,
    ];
    for name in entries {
        let path = source.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, name).unwrap();
    }
    let secret = b"fixture-key-is-not-an-artifact";
    fs::write(source.join("keys"), secret).unwrap();
    fs::create_dir(source.join("working")).unwrap();
    fs::write(source.join("working/edits"), secret).unwrap();
    let summary = json!({"artifacts":4,"required_key_ids":["owner-key"]});
    let compressed = bundle::pack(&source, store, &summary).unwrap();
    let destination = root.0.join("restore");
    fs::create_dir(&destination).unwrap();
    let owner = fs::metadata(&destination).unwrap().uid();
    assert_eq!(
        bundle::unpack(&compressed, &destination, Uuid::new_v4(), owner),
        Err("wrong_store")
    );
    assert_eq!(
        bundle::unpack(&compressed, &destination, store, owner).unwrap(),
        summary
    );
    for name in entries {
        assert_eq!(fs::read(destination.join(name)).unwrap(), name.as_bytes());
    }
    assert!(!destination.join("keys").exists());
    assert!(!destination.join("working/edits").exists());
    assert!(destination.join("edit.lock").is_file());
    symlink(source.join("keys"), source.join("manifests/other.json")).unwrap();
    assert!(bundle::pack(&source, store, &summary).is_err());
}

#[test]
fn ciphertext_binds_destination_metadata_and_authenticates_before_decode() {
    let key = [3; 32];
    let body = b"configuration";
    let sealed = seal(&key, b"binding", body.to_vec()).unwrap();
    assert_ne!(sealed, seal(&key, b"binding", body.to_vec()).unwrap());
    assert_eq!(
        open(&key, b"binding", sealed.clone()).unwrap().as_slice(),
        body
    );
    assert!(open(&key, b"wrong", sealed.clone()).is_err());
    assert!(open(&[4; 32], b"binding", sealed.clone()).is_err());
    assert!(open(&key, b"binding", vec![]).is_err());
    let mut corrupt = sealed;
    corrupt[15] ^= 1;
    assert!(open(&key, b"binding", corrupt).is_err());
}

use std::{
    cell::{Cell, RefCell},
    os::unix::process::ExitStatusExt,
    process::{Command, ExitStatus, Output},
};

fn run_fixture(command: &mut Command) -> std::io::Result<Output> {
    assert_eq!(command.get_program(), "/usr/bin/systemd-run");
    let args = command
        .get_args()
        .map(|a| a.to_str().unwrap())
        .collect::<Vec<_>>();
    assert!(args.contains(&"User=rpt-advanced"));
    assert!(
        args.iter()
            .any(|a| a.starts_with("LoadCredential=rpt-advanced.aead.image-key-1:"))
    );
    let ix = args
        .iter()
        .position(|a| *a == "/usr/bin/rpt-advanced-store")
        .unwrap()
        + 1;
    let args = &args[ix..];
    let root = Path::new(args[1]);
    let state = root.join("state.json");
    let summary = || crate::load(&state).unwrap();
    let result = match args[0] {
        "backup" => {
            fs::copy(&state, Path::new(args[3]).join("state.json")).unwrap();
            summary()
        }
        "verify-restore" => summary(),
        "inspect" => {
            let mut value = summary();
            value["working_sha256"] = json!("working");
            value["maintenance"] = json!({"status":"none"});
            value
        }
        "restore" => {
            assert_eq!(args[4], "image-key-1");
            assert_eq!(args[5], "state");
            assert_eq!(args[6], "working");
            let revision = Uuid::new_v4();
            let mut value = summary();
            value["desired_revision"] = json!(revision);
            crate::save(&state, &value).unwrap();
            json!({"status":"complete","revision":revision,"activation":"pending"})
        }
        _ => panic!(),
    };
    Ok(response(result, true))
}

fn response(result: Value, success: bool) -> Output {
    Output {
        stdout: result.to_string().into_bytes(),
        stderr: vec![],
        status: ExitStatus::from_raw(if success { 0 } else { 256 }),
    }
}

fn graph(root: &Path) -> Uuid {
    let selected = Uuid::new_v4();
    let id = Uuid::new_v4();
    fs::create_dir(root.join("store")).unwrap();
    fs::create_dir(root.join("destination")).unwrap();
    fs::create_dir(root.join("image-credentials")).unwrap();
    crate::save(
        &root.join("rpt_advanced.service.json"),
        &json!({"store_path":root.join("store"),"store_uuid":id,"write_key_id":"image-key-1"}),
    )
    .unwrap();
    for name in ["rpt-advanced.aead.image-key-1", "rpt-advanced.backup-key"] {
        fs::write(root.join("image-credentials").join(name), [3; 32]).unwrap();
    }
    crate::save(
        &root.join("store/state.json"),
        &json!({
            "status":"complete","state_sha256":"state","artifacts":0,"desired_revision":selected,
            "last_known_good_revision":selected,"required_key_ids":["image-key-1"]
        }),
    )
    .unwrap();
    selected
}

#[test]
fn publication_authentication_and_rollback_have_strict_order() {
    let root = Fixture::new();
    let active = graph(&root.0);
    let dest = Uuid::new_v4();
    let dir = root.0.join("destination");
    let events = RefCell::new(Vec::new());
    let rollback = Cell::new(false);
    let mount = || Ok(crate::destination::test_lease(&dir, dest));
    let probe = || Ok(active);
    let stop = || {
        events.borrow_mut().push("stop");
        Ok(())
    };
    let start = |_: Uuid| {
        events.borrow_mut().push("start");
        if rollback.replace(false) {
            Err("activation_failed")
        } else {
            Ok("rollback".into())
        }
    };
    let mut host = Host {
        config: &root.0,
        state: &root.0,
        stages: &root.0,
        credentials: Some(root.0.join("image-credentials")),
        run: &run_fixture,
        active: &probe,
        mount: &mount,
        stop: &stop,
        resume: &|| panic!("a successful reservation needs explicit activation"),
        start: &start,
    };
    let job = Uuid::new_v4();
    let receipt = host.backup(job, "manual").unwrap();
    let id = Uuid::parse_str(receipt["backup_id"].as_str().unwrap()).unwrap();
    assert_eq!(host.inventory().unwrap(), json!([receipt]));
    assert_eq!(
        host.restore(job, id, Uuid::new_v4()),
        Err("wrong_destination")
    );
    let path = dir.join(format!("{id}.rpt"));
    let sealed = fs::read(&path).unwrap();
    fs::write(&path, b"tampered").unwrap();
    assert!(host.restore(job, id, dest).is_err());
    assert_eq!(host.inventory().unwrap(), json!([]));
    fs::remove_file(&path).unwrap();
    assert_eq!(host.inventory().unwrap(), json!([]));
    symlink("loop", &path).unwrap();
    assert_eq!(host.inventory(), Err("destination_unavailable"));
    fs::remove_file(&path).unwrap();
    fs::write(&path, &sealed).unwrap();
    host.run = &|_| Ok(response(json!({"error":"secrets_unavailable"}), false));
    assert_eq!(host.restore(job, id, dest), Err("missing_key"));
    assert!(events.borrow().is_empty());
    host.run = &run_fixture;
    host.start = &|_| Err("indeterminate");
    assert_eq!(host.restore(job, id, dest), Err("indeterminate"));
    assert_eq!(*events.borrow(), ["stop"]);
    assert!(root.0.join("restore.json").is_file());
    host.start = &start;
    rollback.set(true);
    let receipt = host.finish().unwrap();
    assert_eq!(receipt["rolled_back"], true);
    assert_eq!(receipt["invocation_id"], "rollback");
    assert_eq!(*events.borrow(), ["stop", "start", "stop", "start"]);
    assert_eq!(host.restore(job, id, dest).unwrap()["rolled_back"], false);
    assert_eq!(host.recover().unwrap(), Value::Null);
    assert_eq!(host.finish().unwrap(), Value::Null);
}

#[test]
fn encrypted_recovery_roundtrips_only_identity_and_separate_key_sets() {
    let source = Fixture::new();
    let dest = Fixture::new();
    graph(&source.0);
    let image = source.0.join("image-credentials");
    fs::write(image.join("rpt-advanced.aead.historical-key"), [41; 32]).unwrap();
    fs::write(image.join("ca.key"), [9; 32]).unwrap();
    let export = source.0.join("backup");
    let file = export.to_str().unwrap().to_owned();
    let password = b"strong test recovery passphrase";
    let write = ["export".into(), file.clone()];
    let read = ["import".into(), file];
    let source_host = Host {
        config: &source.0,
        ..appliance()
    };
    let destination = Host {
        config: &dest.0,
        ..appliance()
    };
    assert_eq!(
        source_host.recovery(&write, &password[..], false),
        Err("root_required")
    );
    assert_eq!(
        source_host.recovery(&write, &b"short"[..], true),
        Err("invalid_passphrase")
    );
    assert_eq!(source_host.recovery(&[], &password[..], true), Err("usage"));
    source_host.recovery(&write, &password[..], true).unwrap();
    let ciphertext = fs::read(&export).unwrap();
    assert!(!ciphertext.windows(32).any(|s| s == [41; 32]));
    assert_eq!(
        destination.recovery(&read, &b"wrong passphrase"[..], true),
        Err(DAMAGED)
    );
    let recovered = dest.0.join("recovered-store");
    assert!(!recovered.exists());
    destination.recovery(&read, &password[..], true).unwrap();
    assert_eq!(
        crate::load(&recovered.join("store.json")).unwrap()["store_uuid"],
        crate::load(&source.0.join(SERVICE)).unwrap()["store_uuid"]
    );
    for name in [
        "rpt-advanced.aead.historical-key",
        "rpt-advanced.aead.image-key-1",
        BACKUP_KEY,
    ] {
        let key = recovered.join(name);
        assert_eq!(fs::metadata(&key).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::read(key).unwrap(), fs::read(image.join(name)).unwrap());
    }
    assert!(!recovered.join("ca.key").exists());
    assert!(destination.recovery(&read, &password[..], true).is_err());
    assert!(source_host.recovery(&read, &password[..], true).is_err());
    assert!(recovery_cli(&[]).is_err());
}

#[test]
fn nonprovisioned_jobs_and_invalid_settings_fail_before_system_actions() {
    let id = Uuid::new_v4();
    assert!(backup(id, "manual").is_err());
    assert!(inventory().is_err());
    assert!(restore(id, id, id).is_err());
    assert_eq!(recover(), Ok(Value::Null));
    assert_eq!(finish_recovery(), Ok(Value::Null));
    let root = Fixture::new();
    let host = Host {
        config: &root.0,
        ..appliance()
    };
    let invalid = json!({"store_path":"relative","store_uuid":id,"write_key_id":"a"});
    crate::save(&root.0.join(SERVICE), &invalid).unwrap();
    assert!(host.store().is_err());
    assert!(!valid_key(""));
    let bad = root.0.join("rpt-advanced.aead.bad.key");
    fs::write(&bad, []).unwrap();
    assert_eq!(key_names(&root.0, "a"), Err(MISSING));
    assert!(read_key(&root.0).is_err());
    assert!(read_key(&bad).is_err());
    for (error, expected) in [
        ("wrong_store", "wrong_store"),
        ("external_edit", "external_edit"),
        ("invalid_graph", "invalid_graph"),
        ("unrecognized", UNAVAILABLE),
    ] {
        assert_eq!(
            summary(response(json!({"error":error}), false)),
            Err(expected)
        );
    }
}

#[test]
fn activation_races_and_contended_capture_never_publish() {
    let root = Fixture::new();
    let selected = graph(&root.0);
    let dir = root.0.join("destination");
    let mount = || Ok(crate::destination::test_lease(&dir, Uuid::nil()));
    let mut host = Host {
        config: &root.0,
        state: &root.0,
        stages: &root.0,
        credentials: Some(root.0.join("image-credentials")),
        run: &run_fixture,
        active: &|| Ok(Uuid::nil()),
        mount: &mount,
        ..appliance()
    };
    let request = Uuid::new_v4();
    assert_eq!(
        host.backup(request, "scheduled"),
        Err("activation_conflict")
    );
    let first = Cell::new(true);
    let changed = || {
        Ok(if first.replace(false) {
            selected
        } else {
            Uuid::nil()
        })
    };
    host.active = &changed;
    assert_eq!(host.backup(request, "manual"), Err("activation_conflict"));
    let path = root.0.join("store/state.json");
    let mut pending = crate::load(&path).unwrap();
    pending["last_known_good_revision"] = Value::Null;
    crate::save(&path, &pending).unwrap();
    first.set(true);
    assert_eq!(host.backup(request, "manual"), Err("activation_conflict"));
    host.run = &|_| Ok(response(json!({"error":"conflict"}), false));
    assert_eq!(host.backup(request, "manual"), Err(RETRY));
    assert_eq!(host.inventory(), Ok(json!([])));
}

#[test]
fn completed_object_requires_bound_record_and_size() {
    let root = Fixture::new();
    let id = Uuid::new_v4();
    let lease = crate::destination::test_lease(&root.0, id);
    let metadata = root.0.join(format!("{id}.json"));
    let ciphertext = root.0.join(format!("{id}.rpt"));
    fs::write(&ciphertext, b"extra").unwrap();
    let mut record = json!(Record {
        binding: Binding {
            format: 1,
            destination_id: id,
            backup_id: id,
            request_id: id,
            revision: id,
            created_at: 0,
            trigger: "manual".into()
        },
        sha256: "bad".into(),
        size: 5
    });
    for (field, value) in [
        ("format", json!(2)),
        ("destination_id", json!(Uuid::nil())),
        ("backup_id", json!(Uuid::nil())),
    ] {
        let original = std::mem::replace(&mut record["binding"][field], value);
        crate::save(&metadata, &record).unwrap();
        assert!(fetch(&lease, id, &[1; 32]).is_err());
        record["binding"][field] = original;
    }
    crate::save(&metadata, &record).unwrap();
    assert!(fetch(&lease, id, &[1; 32]).is_err());
}

fn stream(store: Uuid, entries: &[(&str, usize)], trailer: &[u8]) -> Vec<u8> {
    use flate2::{Compression, write::ZlibEncoder};
    fn frame(out: &mut impl Write, data: &[u8]) {
        out.write_all(&(data.len() as u32).to_be_bytes()).unwrap();
        out.write_all(data).unwrap();
    }
    let mut out = ZlibEncoder::new(vec![], Compression::fast());
    frame(
        &mut out,
        json!({"store_uuid":store,"summary":{"artifacts":entries.len().saturating_sub(1)}})
            .to_string()
            .as_bytes(),
    );
    for (name, size) in entries {
        frame(&mut out, name.as_bytes());
        frame(&mut out, &vec![0; *size]);
    }
    frame(&mut out, &[]);
    out.write_all(trailer).unwrap();
    out.finish().unwrap()
}

#[test]
fn reject_noncanonical_entries_duplicate_names_extra_data_and_budget_overrun() {
    let store = Uuid::new_v4();
    let root = Fixture::new();
    let owner = fs::metadata(&root.0).unwrap().uid();
    for name in [
        "../state.json",
        "objects/../name.json",
        "private/bad/name.sealed.json",
        "objects/file",
    ] {
        assert_eq!(
            bundle::unpack(&stream(store, &[(name, 1)], &[]), &root.0, store, owner),
            Err(DAMAGED)
        );
    }
    assert_eq!(
        bundle::unpack(&stream(store, &[], &[]), &root.0, store, owner),
        Err(DAMAGED)
    );
    for (entries, trailer) in [
        (&[("state.json", 1), ("state.json", 1)][..], &[][..]),
        (&[("state.json", 0)][..], &[1][..]),
    ] {
        let dest = Fixture::new();
        assert_eq!(
            bundle::unpack(&stream(store, entries, trailer), &dest.0, store, owner),
            Err(DAMAGED)
        );
    }
    let source = root.0.join("state.json");
    fs::write(&source, b"marker").unwrap();
    assert_eq!(
        bundle::unpack(
            &stream(store, &[("state.json", 0)], &[]),
            &root.0,
            store,
            owner
        ),
        Err(STORAGE)
    );
    fs::hard_link(&source, root.0.join("external")).unwrap();
    assert!(bundle::pack(&root.0, store, &json!({})).is_err());
    let mut entries = vec![("state.json", 1)];
    let names: Vec<_> = (0..8).map(|i| format!("manifests/{i}.json")).collect();
    entries.extend(names.iter().map(|name| (name.as_str(), 8 << 20)));
    let dest = Fixture::new();
    assert_eq!(
        bundle::unpack(&stream(store, &entries, &[]), &dest.0, store, owner),
        Err(LIMIT)
    );
}

#[test]
fn preexisting_non_directories_cannot_redirect_extraction() {
    let store = Uuid::new_v4();
    for name in ["manifests", "working"] {
        let root = Fixture::new();
        fs::write(root.0.join(name), b"occupied").unwrap();
        let entries = [("state.json", 0), ("manifests/current.json", 0)];
        assert_eq!(
            bundle::unpack(
                &stream(store, &entries, &[]),
                &root.0,
                store,
                fs::metadata(&root.0).unwrap().uid()
            ),
            Err(STORAGE)
        );
    }
}

#[test]
fn fifo_is_not_a_regular_artifact() {
    let root = Fixture::new();
    use rustix::fs::{CWD, Mode, mkfifoat};
    mkfifoat(CWD, root.0.join("state.json"), Mode::RUSR).unwrap();
    assert_eq!(
        bundle::pack(&root.0, Uuid::new_v4(), &json!({})),
        Err(DAMAGED)
    );
}

#[test]
fn reject_untrusted_recovery_files_and_never_replace_an_export() {
    let source = Fixture::new();
    let dest = Fixture::new();
    graph(&source.0);
    let host = Host {
        config: &dest.0,
        ..appliance()
    };
    let password = b"strong offline passphrase\n";
    let file = source.0.join("offline");
    let path = file.to_str().unwrap().to_string();
    let read = ["import".to_owned(), path.clone()];
    assert!(host.recovery(&read, password.as_slice(), true).is_err());
    assert!(
        host.recovery(&["bad".to_owned(), path.clone()], password.as_slice(), true)
            .is_err()
    );
    assert!(
        host.recovery(
            &["import".to_owned(), source.0.to_str().unwrap().to_string()],
            password.as_slice(),
            true
        )
        .is_err()
    );
    fs::write(&file, b"occupied").unwrap();
    assert!(host.recovery(&read, password.as_slice(), true).is_err());
    let export = Host {
        config: &source.0,
        ..appliance()
    };
    assert!(
        export
            .recovery(&["export".to_owned(), path], password.as_slice(), true)
            .is_err()
    );
    assert_eq!(fs::read(&file).unwrap(), b"occupied");
    let header = json!({"store_uuid":Uuid::new_v4(),"write_key_id":"key","keys":["../bad"]});
    let mut data = header.to_string().into_bytes();
    data.push(b'\n');
    data.extend([17; 32]);
    let salt = [11; 16];
    let mut key = [0; 32];
    argon2::Argon2::default()
        .hash_password_into(password.strip_suffix(b"\n").unwrap(), &salt, &mut key)
        .unwrap();
    let mut message = salt.to_vec();
    message.extend(seal(&key, b"rpt-advanced.offline-recovery.v1", data).unwrap());
    fs::write(&file, message).unwrap();
    assert_eq!(
        host.recovery(&read, password.as_slice(), true),
        Err(DAMAGED)
    );
    assert!(!dest.0.join("bad").exists());
}

/// Exercise the same archived graph across setup faults and boot replay.
fn with_archive(check: impl FnOnce(&mut Host<'_>, Uuid, Uuid, Uuid)) {
    let root = Fixture::new();
    let active = graph(&root.0);
    let dest = Uuid::new_v4();
    let dir = root.0.join("destination");
    let mount = || Ok(crate::destination::test_lease(&dir, dest));
    let probe = || Ok(active);
    let mut host = Host {
        config: &root.0,
        state: &root.0,
        stages: &root.0,
        credentials: Some(root.0.join("image-credentials")),
        run: &run_fixture,
        active: &probe,
        mount: &mount,
        stop: &|| Ok(()),
        resume: &|| Ok(()),
        start: &|_| Ok("confirmed".into()),
    };
    let job = Uuid::new_v4();
    let receipt = host.backup(job, "manual").unwrap();
    let id = Uuid::parse_str(receipt["backup_id"].as_str().unwrap()).unwrap();
    check(&mut host, job, id, dest);
}

fn operation(cmd: &Command) -> &str {
    cmd.get_args()
        .skip_while(|a| *a != "/usr/bin/rpt-advanced-store")
        .nth(1)
        .unwrap()
        .to_str()
        .unwrap()
}

// The controller can still commit a regular edit between the final snapshot
// and systemd stop. Simulate the Product guard rejecting our stale selector.
fn edit_before_reservation(
    cmd: &mut Command,
    prior: &str,
    observed: &str,
    error: &str,
) -> std::io::Result<Output> {
    let marker = |id: &str| match id {
        "" => json!({"status":"none"}),
        "pending" => json!({"status":"pending"}),
        _ => json!({"status":"completed","request_sha256":id}),
    };
    match operation(cmd) {
        "restore" => {
            let root = cmd
                .get_args()
                .skip_while(|a| *a != "/usr/bin/rpt-advanced-store")
                .nth(2)
                .unwrap();
            let state = Path::new(root).join("state.json");
            let mut edited = crate::load(&state).unwrap();
            edited["state_sha256"] = json!("edited");
            edited["desired_revision"] = json!(Uuid::new_v4());
            crate::save(&state, &edited).unwrap();
            Ok(response(json!({"error":error}), false))
        }
        "inspect" => {
            let mut info: Value = serde_json::from_slice(&run_fixture(cmd)?.stdout).unwrap();
            if observed == "unavailable" && info["state_sha256"] == "edited" {
                info["status"] = json!("unavailable");
                info["maintenance"] = marker(prior);
                return Ok(response(info, true));
            }
            info["maintenance"] = marker(if info["state_sha256"] == "edited" {
                observed
            } else {
                prior
            });
            Ok(response(info, true))
        }
        _ => run_fixture(cmd),
    }
}

#[test]
fn competing_controller_edit_fails_restore_without_activating_the_edit() {
    for reboot in [false, true] {
        with_archive(|host, job, id, dest| {
            host.start = &|_| panic!("never apply a competing edit");
            let report = if reboot {
                host.stop = &|| Err("power_loss");
                host.resume = &|| panic!("PID 1 starts the controller after offline recovery");
                host.run = &|cmd| edit_before_reservation(cmd, "prior", "prior", "conflict");
                assert_eq!(host.restore(job, id, dest), Err("power_loss"));
                host.recover().unwrap()
            } else {
                host.run = &|cmd| edit_before_reservation(cmd, "", "", "conflict");
                host.restore(job, id, dest).unwrap()
            };
            assert_eq!(
                report,
                json!({
                    "request_id":job,"backup_id":id,"destination_id":dest,
                    "revision":null,"rolled_back":false,"error":"store_changed"
                })
            );
            assert_eq!(
                crate::load(&host.state.join("restore-result.json")).unwrap(),
                report
            );
            assert!(!host.state.join("restore.json").exists());
            assert_eq!(host.recover(), Ok(Value::Null));
            assert_eq!(host.finish(), Ok(Value::Null));
            let edited = crate::load(&host.state.join("store/state.json")).unwrap();
            assert_eq!(edited["state_sha256"], "edited");
            assert_ne!(
                edited["desired_revision"],
                edited["last_known_good_revision"]
            );
        });
    }
}

#[test]
fn ambiguous_destination_changes_keep_the_exact_restore_intent() {
    for (observed, error) in [
        ("new", "conflict"),
        ("pending", "conflict"),
        ("unavailable", "conflict"),
        ("prior", "invalid_graph"),
    ] {
        let run = |cmd: &mut Command| edit_before_reservation(cmd, "prior", observed, error);
        with_archive(|host, job, id, dest| {
            let host = Host {
                run: &run,
                credentials: host.credentials.clone(),
                resume: &|| panic!("uncertain publication"),
                start: &|_| panic!("uncertain publication"),
                ..*host
            };
            assert_eq!(host.restore(job, id, dest), Err(RECOVERY));
            assert!(host.state.join("restore.json").is_file());
            assert!(!host.state.join("restore-result.json").exists());
        });
    }
}

#[test]
fn a_working_file_edit_alone_can_invalidate_the_preboot_selector() {
    with_archive(|host, job, id, dest| {
        host.stop = &|| Err("power_loss");
        assert_eq!(host.restore(job, id, dest), Err("power_loss"));
        host.run = &|cmd| match operation(cmd) {
            "restore" => Ok(response(json!({"error":"conflict"}), false)),
            "inspect" => {
                let mut info: Value = serde_json::from_slice(&run_fixture(cmd)?.stdout).unwrap();
                info["working_sha256"] = json!("edited");
                Ok(response(info, true))
            }
            _ => panic!("unexpected recovery operation"),
        };
        let result = host.recover().unwrap();
        assert_eq!(result["error"], "store_changed");
        assert_eq!(result["request_id"], json!(job));
        assert!(!host.state.join("restore.json").exists());
    });
}

#[test]
fn offline_conflict_without_a_new_selector_or_during_rollback_stays_pending() {
    with_archive(|host, job, id, dest| {
        host.stop = &|| Err("power_loss");
        host.resume = &|| panic!("the offline gate must not start the controller");
        assert_eq!(host.restore(job, id, dest), Err("power_loss"));
        fn conflict(cmd: &mut Command) -> std::io::Result<Output> {
            if operation(cmd) == "restore" {
                Ok(response(json!({"error":"conflict"}), false))
            } else {
                run_fixture(cmd)
            }
        }
        host.run = &conflict;
        assert_eq!(host.recover(), Err(RETRY));
        host.run = &run_fixture;
        assert!(host.recover().unwrap()["revision"].is_string());
        host.start = &|_| Err("activation_failed");
        assert_eq!(host.finish(), Err("power_loss"));
        host.run = &conflict;
        assert_eq!(host.recover(), Err(RECOVERY));
        let pending = crate::load(&host.state.join("restore.json")).unwrap();
        assert_eq!(pending["rolling_back"], true);
        assert!(!host.state.join("restore-result.json").exists());
    });
}

#[test]
fn aborted_restore_cannot_be_retried_after_power_loss_before_resuming() {
    with_archive(|host, job, id, dest| {
        host.run = &|cmd| edit_before_reservation(cmd, "prior", "prior", "conflict");
        host.resume = &|| Err("power_loss");
        assert_eq!(host.restore(job, id, dest), Err("power_loss"));
        host.run = &|_| panic!("must never replay an aborted restore");
        let report = host.recover().unwrap();
        assert_eq!(report["error"], "store_changed");
        assert_eq!(
            crate::load(&host.state.join("restore-result.json")).unwrap(),
            report
        );
        assert_eq!(host.finish(), Ok(Value::Null));
    });
}

#[test]
fn interrupted_restore_before_reservation_and_after_publication_replays_offline_only_once() {
    with_archive(|host, job, id, dest| {
        host.stop = &|| Err("power_loss");
        assert_eq!(host.restore(job, id, dest), Err("power_loss"));
        let frozen = crate::load(&host.state.join("restore.json")).unwrap();
        assert!(frozen["revision"].is_null());
        assert_eq!(host.restore(job, id, dest), Err(RECOVERY));
        assert_eq!(host.finish(), Err(RECOVERY));
        host.mount = &|| Err("offline");
        let report = host.recover().unwrap();
        assert_eq!(report["request_id"], json!(job));
        assert!(report["revision"].is_string());
        let updated = crate::load(&host.state.join("restore.json")).unwrap();
        for field in [
            "before",
            "working",
            "selected",
            "backup_id",
            "destination_id",
            "request_id",
        ] {
            assert_eq!(updated[field], frozen[field]);
        }
        host.run = &|_| panic!("a completed reservation must not run twice");
        assert_eq!(host.recover().unwrap(), report);
        let mut report = report;
        report["invocation_id"] = json!("confirmed");
        assert_eq!(host.finish().unwrap(), report);
        assert_eq!(
            crate::load(&host.state.join("restore-result.json")).unwrap(),
            report
        );
        assert_eq!(host.recover(), Ok(Value::Null));
    });
}

#[test]
fn changed_snapshot_or_destination_does_not_overwrite_another_operation() {
    with_archive(|host, job, id, dest| {
        host.stop = &|| panic!("invalid staged data should fail before downtime");
        host.run = &|cmd| {
            if operation(cmd) == "verify-restore" {
                Ok(response(json!({}), true))
            } else {
                run_fixture(cmd)
            }
        };
        assert_eq!(host.restore(job, id, dest), Err(DAMAGED));
        host.run = &|cmd| {
            if operation(cmd) == "backup" {
                Ok(response(json!({"state_sha256":"new"}), true))
            } else {
                run_fixture(cmd)
            }
        };
        assert_eq!(host.restore(job, id, dest), Err("store_changed"));
        host.run = &|cmd| {
            if operation(cmd) == "inspect" {
                Ok(response(json!({"maintenance":{"status":"pending"}}), true))
            } else {
                run_fixture(cmd)
            }
        };
        assert_eq!(host.restore(job, id, dest), Err(RECOVERY));
        host.stop = &|| Ok(());
        host.run = &|cmd| {
            if operation(cmd) == "restore" {
                Ok(response(json!({"error":"external_edit"}), false))
            } else {
                run_fixture(cmd)
            }
        };
        assert_eq!(host.restore(job, id, dest), Err("external_edit"));
        assert_eq!(host.recover(), Ok(Value::Null));
        host.run = &|cmd| {
            if operation(cmd) == "restore" {
                Ok(response(json!({"revision":Uuid::new_v4()}), true))
            } else {
                run_fixture(cmd)
            }
        };
        host.start = &|_| Err("invalid");
        assert_eq!(host.restore(job, id, dest), Err(RECOVERY));
        assert!(host.state.join("restore.json").is_file());
    });
}

#[test]
fn rollback_is_itself_resumable_and_cannot_repeat_if_activation_still_fails() {
    with_archive(|host, job, id, dest| {
        host.start = &|_| Err("activation_failed");
        assert_eq!(host.restore(job, id, dest), Err("activation_failed"));
        host.run = &|_| panic!("rollback already published");
        assert_eq!(host.finish(), Err("activation_failed"));
        host.start = &|_| Ok("confirmed".into());
        let completed = host.finish().unwrap();
        assert_eq!(completed["rolled_back"], true);
        assert_eq!(completed["error"], "activation_failed");
    });
}

#[test]
fn unselected_replacement_store_can_install_without_a_rollback_target() {
    with_archive(|host, job, id, dest| {
        host.run = &|cmd| match operation(cmd) {
            "inspect" => Ok(response(
                json!({"maintenance":{"status":"none"},"status":"unselected"}),
                true,
            )),
            "restore" => {
                let args = cmd.get_args().collect::<Vec<_>>();
                assert_eq!(&args[args.len() - 2..], ["none", "empty"]);
                Ok(response(json!({"revision":Uuid::new_v4()}), true))
            }
            _ => run_fixture(cmd),
        };
        host.start = &|_| Err("activation_failed");
        assert_eq!(host.restore(job, id, dest), Err("activation_failed"));
        assert!(host.state.join("restore.json").exists());
    });
}

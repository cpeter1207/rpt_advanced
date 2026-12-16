//! Read and publish operation receipts through the real isolated edit guard.
use super::*;
use rptadv_peer_support::working_files::{WorkingFiles, transaction::new_identity};
use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf};

const BOOT: &str = "f7000000-0000-4000-8000-000000000001";
const PAST: &str = "f7000000-0000-4000-8000-000000000002";
const REQUEST: &str = "f7000000-0000-4000-8000-000000000003";
const TARGET: &str = "f7000000-0000-4000-8000-000000000004";

struct Store(PathBuf);
impl Store {
    fn new() -> (Self, WorkingFiles) {
        let id = new_identity().unwrap();
        let path = std::env::temp_dir().join(format!("rpt-operation-review-{id}"));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let root = Self(path);
        let store = WorkingFiles::provision(&root.0, id).unwrap();
        (root, store)
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn receipt(boot: &str, request: &str, phase: Phase, time: u64) -> Value {
    let configuration = if phase == Phase::Draft {
        json!({"submitted":false})
    } else {
        json!({"submitted":true,"expected_active_revision":"r1","targets":[TARGET],
               "action":{"action":"radio_maintenance","operation":"get_mixer","target":"receive"}})
    };
    json!({"boot":boot,"request":request,"version":request,"time":time,"protected":0,
           "actor":"fixture","phase":phase.name(),"configuration":configuration,"outcomes":{}})
}

#[test]
fn station_recovery_reserves_only_local_apply_receipts() {
    let (_root, store) = Store::new();
    let guard = store.try_edit().unwrap();
    let boot = BOOT.parse().unwrap();
    let request = REQUEST.parse().unwrap();
    let actor = station_recovery::actor(boot);
    assert!(ServiceId::new(&actor).is_ok());
    assert_eq!(
        station_recovery::http_actor(&actor, boot),
        Err(Fault::Forbidden)
    );
    assert_eq!(station_recovery::http_actor("cli", boot), Ok("cli"));
    let row = receipt(BOOT, REQUEST, Phase::Completed, now().unwrap());
    let bytes = serde_json::to_vec(&json!({"format_version":1,"requests":[row]})).unwrap();
    guard.replace_operations(None, &bytes, MAX_BYTES).unwrap();
    let mut ledger = Ledger::read(&guard, boot).unwrap();
    assert_eq!(ledger.station_receipt(boot, request), Err(Fault::Missing));
    ledger.rows.get_mut(&(boot, request)).unwrap().actor = actor;
    assert_eq!(ledger.station_receipt(boot, request), Err(Fault::Missing));
}

#[test]
fn host_operations_distinguish_lock_contention_from_storage_failure() {
    let (root, files) = Store::new();
    let headers = HeaderMap::new();
    let target = format!("/review/v1/operations/{BOOT}/{REQUEST}/");
    let request = OperationInput {
        actor: HOST_RELOAD,
        connection: None,
        method: Method::PUT,
        headers: &headers,
        target: &target,
        body: br#"{"configuration":{"submitted":true,"action":{"action":"reload_configuration"}}}"#,
    };

    let competing_edit = files.try_edit().unwrap();
    assert!(matches!(request.try_edit(&files), Err(Fault::Conflict)));
    drop(competing_edit);
    assert!(request.try_edit(&files).is_ok());

    let lock = root.0.join("edit.lock");
    let unavailable = root.0.join("held-edit-lock");
    fs::rename(&lock, &unavailable).unwrap();
    let fault = request.try_edit(&files).err();
    fs::rename(&unavailable, &lock).unwrap();
    assert_eq!(fault, Some(Fault::Storage));
    assert!(request.try_edit(&files).is_ok());
}

#[test]
fn historic_submissions_never_replay_and_history_bounds_preserve_current_requests() {
    let (_root, store) = Store::new();
    let guard = store.try_edit().unwrap();
    let boot = BOOT.parse().unwrap();
    assert!(Ledger::read(&guard, boot).unwrap().rows.is_empty());

    let time = now().unwrap();
    let expired = time - RETAIN_SECONDS - 1;
    let mut rows = vec![
        receipt(BOOT, REQUEST, Phase::Draft, expired),
        receipt(PAST, REQUEST, Phase::Completed, expired),
        receipt(PAST, TARGET, Phase::Frozen, time),
    ];
    for number in 0..MAX_HISTORICAL_REQUESTS {
        let request = format!("f7100000-0000-4000-8000-{number:012x}");
        rows.push(receipt(PAST, &request, Phase::Draft, time - 10));
    }
    let doc = json!({"format_version":1,"requests":rows});
    let bytes = serde_json::to_vec(&doc).unwrap();
    guard.replace_operations(None, &bytes, MAX_BYTES).unwrap();
    let mut ledger = Ledger::read(&guard, boot).unwrap();
    let past = PAST.parse().unwrap();
    let request = REQUEST.parse().unwrap();
    let target = TARGET.parse().unwrap();
    assert_eq!(ledger.rows.len(), MAX_HISTORICAL_REQUESTS + 1);
    assert!(ledger.rows[&(boot, request)].phase == Phase::Draft);
    assert_eq!(ledger.rows[&(boot, request)].version, request);
    assert!(!ledger.rows.contains_key(&(past, request)));
    assert!(ledger.rows[&(past, target)].phase == Phase::Indeterminate);

    let mut stale = ledger.clone();
    ledger.write(&guard, || Ok(())).unwrap();
    assert!(stale.write(&guard, || Ok(())) == Err(Fault::Conflict));
    let reopened = Ledger::read(&guard, boot).unwrap();
    assert_eq!(reopened.rows.len(), ledger.rows.len());
    assert!(reopened.rows[&(past, target)].phase == Phase::Indeterminate);
}

#[test]
fn a_late_receipt_publication_wins_over_a_cold_snapshot_read() {
    let (_root, files) = Store::new();
    let boot = BOOT.parse().unwrap();
    let snapshot = RwLock::new(None);
    // The reader misses the cache before a writer publishes a receipt.
    assert!(snapshot.read().unwrap().is_none());
    let published = {
        let guard = files.try_edit().unwrap();
        let row = receipt(BOOT, REQUEST, Phase::Draft, now().unwrap());
        let bytes = serde_json::to_vec(&json!({"format_version":2,"requests":[row]})).unwrap();
        guard.replace_operations(None, &bytes, MAX_BYTES).unwrap();
        let ledger = Arc::new(Ledger::read(&guard, boot).unwrap());
        *snapshot.write().unwrap() = Some(Arc::clone(&ledger));
        ledger
    };
    let recovered = Ledger::recover_snapshot(&files, boot, &snapshot).unwrap();
    assert!(Arc::ptr_eq(&recovered, &published));
    assert!(
        recovered
            .rows
            .contains_key(&(boot, REQUEST.parse().unwrap()))
    );
}

#[test]
fn ledger_rejects_inconsistent_stored_receipts_and_query_results() {
    let (_root, store) = Store::new();
    let guard = store.try_edit().unwrap();
    let boot = BOOT.parse().unwrap();
    let mut row = receipt(BOOT, REQUEST, Phase::Completed, now().unwrap());
    row["outcomes"][TARGET] = json!("admitted");
    row["results"][TARGET] = json!({"level":380});
    row["submitted_from"] = json!(format!("\"{}\"", "f".repeat(64)));
    let mut stored = None;
    let mut replace = |rows: Vec<Value>| {
        let bytes = serde_json::to_vec(&json!({"format_version":2,"requests":rows})).unwrap();
        guard
            .replace_operations(stored.as_ref(), &bytes, MAX_BYTES)
            .unwrap();
        stored = Some(artifact_sha256(&bytes));
    };
    replace(vec![row.clone()]);
    let valid = Ledger::read(&guard, boot).unwrap();
    let key = (boot, REQUEST.parse().unwrap());
    let target = TARGET.parse().unwrap();
    assert!(matches!(
        valid.rows[&key].results[&target],
        maintenance::QueryResult::Mixer { level: 380 }
    ));
    assert!(valid.rows[&key].submitted_from.is_some());

    for (path, invalid) in [
        ("/actor".into(), json!("invalid actor")),
        ("/phase".into(), json!("draft")),
        ("/protected".into(), json!(256)),
        ("/configuration/targets/0".into(), json!(PAST)),
        ("/submitted_from".into(), json!("invalid-tag")),
        (format!("/outcomes/{TARGET}"), json!("rejected")),
        (format!("/outcomes/{TARGET}"), json!("unknown")),
        (format!("/results/{TARGET}/level"), json!(1000)),
    ] {
        let mut invalid_row = row.clone();
        *invalid_row.pointer_mut(&path).unwrap() = invalid;
        replace(vec![invalid_row]);
        assert!(
            Ledger::read(&guard, boot).err() == Some(Fault::Storage),
            "{path}"
        );
    }
    replace(vec![row.clone(), row]);
    assert!(Ledger::read(&guard, boot).err() == Some(Fault::Storage));
}

#[test]
fn current_boot_summary_without_its_volatile_operands_cannot_be_used_for_an_edit() {
    use crate::configuration_transaction::tests::{
        RuntimeFixture, with_confirmed_management_store,
    };

    with_confirmed_management_store(|store| {
        let app = Coordinator::new(
            store,
            KeyId::new("example").unwrap(),
            "/review/v1",
            Arc::new(RuntimeFixture::default()),
        )
        .unwrap();
        let boot = app.boot.to_string();
        let guard = app.backend.store.files.try_edit().unwrap();
        let mut row = receipt(&boot, REQUEST, Phase::Draft, now().unwrap());
        row["protected"] = json!(2);
        row["configuration"]["action"] = json!({"action":"execute_dtmf"});
        let bytes = serde_json::to_vec(&json!({"format_version":2,"requests":[row]})).unwrap();
        guard.replace_operations(None, &bytes, MAX_BYTES).unwrap();

        let readback = Ledger::read(&guard, app.boot).unwrap();
        let saved = &readback.rows[&(app.boot, REQUEST.parse().unwrap())];
        assert_eq!(saved.protected, 2);
        assert_eq!(saved.operands.mask(), 0);
        assert!(matches!(
            app.backend.read_ledger(&guard),
            Err(Fault::Storage)
        ));
        assert_eq!(guard.read_operations(MAX_BYTES).unwrap().unwrap(), bytes);
    });
}

#[test]
fn blocked_finalization_keeps_unknown_receipts_absent_and_marks_frozen_receipts() {
    use crate::configuration_transaction::tests::{
        RuntimeFixture, with_confirmed_management_store,
    };

    with_confirmed_management_store(|store| {
        let app = Coordinator::new(
            store,
            KeyId::new("example").unwrap(),
            "/review/v1",
            Arc::new(RuntimeFixture::default()),
        )
        .unwrap();
        let files = &app.backend.store.files;
        let guard = files.try_edit().unwrap();
        let boot = app.boot.to_string();
        let time = now().unwrap();
        let bytes = serde_json::to_vec(&json!({"format_version":2,"requests":[
            receipt(&boot, REQUEST, Phase::Frozen, time),
            receipt(&boot, TARGET, Phase::Draft, time)
        ]}))
        .unwrap();
        guard.replace_operations(None, &bytes, MAX_BYTES).unwrap();
        let readback = Arc::new(Ledger::read(&guard, app.boot).unwrap());
        *app.backend.ledger.write().unwrap() = Some(Arc::clone(&readback));

        assert!(matches!(files.try_edit(), Err(CaptureError::Busy)));
        let request = REQUEST.parse().unwrap();
        let unrelated = TARGET.parse().unwrap();
        let missing = PAST.parse().unwrap();
        let reject = |id| {
            assert_eq!(
                app.backend.finish_operation(
                    (app.boot, id),
                    Phase::Completed,
                    BTreeMap::from([(unrelated, "admitted")]),
                    BTreeMap::new(),
                ),
                Err(Fault::DurabilityUnknown)
            );
            assert_eq!(guard.read_operations(MAX_BYTES).unwrap().unwrap(), bytes);
            app.backend.operation_snapshot().unwrap()
        };
        let unchanged = reject(missing);
        assert_eq!(
            stage::operations(&app.api.mount, &unchanged.index(app.boot)),
            stage::operations(&app.api.mount, &readback.index(app.boot))
        );
        assert_eq!(
            unchanged.document(&app.api, app.boot, missing),
            Err(Fault::Missing)
        );

        let uncertain = reject(request);
        let original = readback.document(&app.api, app.boot, request).unwrap();
        assert_eq!(original["receipt"]["state"], "submitted");
        let mut expected = original;
        expected["receipt"]["state"] = json!("indeterminate");
        assert_eq!(
            uncertain.document(&app.api, app.boot, request).unwrap(),
            expected
        );
        assert_eq!(
            uncertain.document(&app.api, app.boot, unrelated),
            readback.document(&app.api, app.boot, unrelated)
        );
    });
}

#[test]
fn reopened_query_receipt_requires_its_valid_submission_tag_and_action_fields() {
    let (_root, files) = Store::new();
    let guard = files.try_edit().unwrap();
    let boot = BOOT.parse().unwrap();
    let request = REQUEST.parse().unwrap();
    let api = Api::new("/review/v1").unwrap();
    let mut row = receipt(BOOT, REQUEST, Phase::Completed, now().unwrap());
    let query = json!({"action": "controller_query", "operation": "status"});
    row["configuration"]["action"] = query.clone();
    row["outcomes"][TARGET] = json!("admitted");
    let href = format!("/review/v1/status/ports/{TARGET}/");
    row["results"][TARGET] = json!({"href": href});
    let digest = "a".repeat(64);
    row["submitted_from"] = json!(format!("\"{digest}\""));

    let mut prior = None;
    let mut install = |row: &Value| {
        let bytes = serde_json::to_vec(&json!({"format_version": 2, "requests": [row]})).unwrap();
        guard
            .replace_operations(prior.as_ref(), &bytes, MAX_BYTES)
            .unwrap();
        prior = Some(artifact_sha256(&bytes));
    };
    install(&row);
    let read = || Ledger::read(&guard, boot)?.document(&api, boot, request);
    let original = read().unwrap();
    assert_eq!(original["receipt"]["state"], "completed");
    assert_eq!(original["receipt"]["outcomes"][0]["result"]["href"], href);

    for (description, location, bad_value) in [
        (
            "missing opening quote",
            "/submitted_from",
            json!(format!("x{digest}\"")),
        ),
        (
            "missing closing quote",
            "/submitted_from",
            json!(format!("\"{digest}x")),
        ),
        (
            "nonhex fingerprint",
            "/submitted_from",
            json!(format!("\"{}g\"", "a".repeat(63))),
        ),
        (
            "unrecognized configuration field",
            "/configuration/extra",
            json!(true),
        ),
        (
            "maintenance lease on a status query",
            "/configuration/maintenance_lease",
            json!("/review/v1/radio-maintenance/leases/example/"),
        ),
    ] {
        let mut damaged = row.clone();
        let (parent, field) = location.rsplit_once('/').unwrap();
        damaged.pointer_mut(parent).unwrap()[field] = bad_value;
        install(&damaged);
        assert!(matches!(read(), Err(Fault::Storage)), "{description}");
    }
    install(&row);
    assert_eq!(read().unwrap(), original);
}

#[test]
fn receipt_index_reads_each_boot_scoped_record_in_stable_order() {
    let (_root, store) = Store::new();
    let guard = store.try_edit().unwrap();
    let boot = BOOT.parse().unwrap();
    let past = PAST.parse().unwrap();
    let request = REQUEST.parse().unwrap();
    let time = now().unwrap();
    let api = Api::new("/review/v1").unwrap();

    let result_href = format!("/review/v1/status/ports/{TARGET}/");
    let mut historical = receipt(PAST, REQUEST, Phase::Completed, time);
    historical["configuration"] = json!({
        "submitted": true,
        "expected_active_revision": "r1",
        "targets": [TARGET],
        "action": {"action": "controller_query", "operation": "status"}
    });
    historical["outcomes"][TARGET] = json!("admitted");
    historical["results"][TARGET] = json!({"href": result_href});

    let additional = (0..21)
        .map(|number| format!("f7100000-0000-4000-8000-{number:012x}"))
        .collect::<Vec<_>>();
    let mut rows = vec![historical];
    rows.extend(
        additional
            .iter()
            .rev()
            .map(|id| receipt(BOOT, id, Phase::Draft, time)),
    );
    rows.push(receipt(BOOT, REQUEST, Phase::Draft, time));
    let bytes = serde_json::to_vec(&json!({"format_version": 2, "requests": rows})).unwrap();
    guard.replace_operations(None, &bytes, MAX_BYTES).unwrap();

    let ledger = Ledger::read(&guard, boot).unwrap();
    let index = stage::operations(&api.mount, &ledger.index(boot));
    let expected = std::iter::once(REQUEST)
        .chain(additional.iter().map(String::as_str))
        .map(|id| json!({"href": format!("/review/v1/operations/{BOOT}/{id}/")}))
        .chain(std::iter::once(
            json!({"href": format!("/review/v1/operations/{PAST}/{REQUEST}/")}),
        ))
        .collect::<Vec<_>>();
    assert_eq!(index["boot_id"], BOOT);
    assert_eq!(index["_links"]["item"], json!(expected));
    assert_eq!(
        index["_links"]["rpt:request"],
        json!({"href": format!("/review/v1/operations/{BOOT}/{{request}}/"), "templated": true})
    );

    let (route, _) = api.lookup("/review/v1/operations/").unwrap();
    assert_eq!(
        super::super::pagination(None, route, &Method::GET),
        Ok(None)
    );
    assert_eq!(
        super::super::pagination(Some("offset=0&limit=1"), route, &Method::GET),
        Err(Fault::Malformed)
    );

    let draft = ledger.document(&api, boot, request).unwrap();
    assert_eq!(draft["receipt"], json!({"state": "draft", "outcomes": []}));
    assert_eq!(draft["configuration"], json!({"submitted": false}));
    let readback = ledger.document(&api, past, request).unwrap();
    assert_eq!(readback["_links"]["up"]["href"], "/review/v1/operations/");
    assert_eq!(
        readback["_links"]["self"]["href"],
        format!("/review/v1/operations/{PAST}/{REQUEST}/")
    );
    assert_eq!(
        readback["receipt"],
        json!({
            "state": "completed",
            "outcomes": [{"target": TARGET, "outcome": "admitted", "result": {"href": result_href}}]
        })
    );
    assert_eq!(
        ledger.document(&api, past, TARGET.parse().unwrap()).err(),
        Some(Fault::Missing)
    );
    assert_eq!(guard.read_operations(MAX_BYTES).unwrap(), Some(bytes));
}

#[test]
fn ordinary_draft_validation_keeps_canonical_unique_targets_and_bounded_metadata() {
    let targets = (0..64)
        .map(|number| format!("f7200000-0000-4000-8000-{number:012x}"))
        .collect::<Vec<_>>();
    assert_eq!(
        validate(
            &json!({
                "submitted": false,
                "targets": targets,
                "expected_active_revision": "é".repeat(128)
            }),
            "fixture",
            false
        ),
        Ok(())
    );

    let mut too_many = targets;
    too_many.push(TARGET.into());
    for body in [
        json!({"submitted": "false"}),
        json!({"targets": {}}),
        json!({"targets": [TARGET, TARGET]}),
        json!({"targets": [TARGET.to_ascii_uppercase()]}),
        json!({"targets": too_many}),
        json!({"expected_active_revision": ""}),
        json!({"expected_active_revision": "é".repeat(129)}),
        json!({"desired_etag": null}),
        json!({"working_fingerprint": "unfinished"}),
    ] {
        assert_eq!(
            validate(&body, "fixture", false),
            Err(Fault::Invalid),
            "{body}"
        );
    }
    assert_eq!(
        validate(&json!({"submitted": true}), "fixture", true),
        Err(Fault::Invalid)
    );
}

#[test]
fn configuration_submissions_require_revision_and_reject_retired_restore() {
    let fingerprint = "ab".repeat(32);
    let apply = json!({
        "action":{"action":"apply_configuration"}, "desired_etag":"revision-1"
    });
    let reload = json!({
        "action":{"action":"reload_configuration"}, "desired_etag":"revision-1",
        "working_fingerprint":fingerprint
    });
    let restore = json!({
        "action":{"action":"restore_configuration"}, "desired_etag":"revision-1",
        "working_fingerprint":fingerprint, "restore":"last_known_good"
    });
    let (_root, files) = Store::new();
    let guard = files.try_edit().unwrap();
    let mut row = receipt(PAST, REQUEST, Phase::Completed, now().unwrap());
    row["configuration"] = restore.clone();
    row["configuration"]["submitted"] = json!(true);
    let data = json!({"format_version":2,"requests":[row]});
    guard
        .replace_operations(None, &serde_json::to_vec(&data).unwrap(), MAX_BYTES)
        .unwrap();
    let ledger = Ledger::read(&guard, BOOT.parse().unwrap()).unwrap();
    let entry = &ledger.rows[&(PAST.parse().unwrap(), REQUEST.parse().unwrap())];
    assert!(entry.phase == Phase::Completed);
    assert_eq!(entry.body, data["requests"][0]["configuration"]);
    for selector in ["desired", "last_known_good", "invalid"] {
        let mut retired = restore.clone();
        retired["restore"] = json!(selector);
        assert_eq!(validate(&retired, "fixture", true), Err(Fault::Invalid));
        assert_eq!(validate(&retired, "fixture", false), Err(Fault::Invalid));
        let historical = protected::validate_summary(&retired, 0, "fixture", true);
        assert_eq!(historical.is_ok(), selector != "invalid");
    }
    let mut incomplete = restore.clone();
    incomplete.as_object_mut().unwrap().remove("restore");
    assert_eq!(
        protected::validate_summary(&incomplete, 0, "fixture", true),
        Err(Fault::Invalid)
    );
    assert_eq!(
        protected::validate_summary(&incomplete, 0, "fixture", false),
        Ok(())
    );
    assert_eq!(
        validate(
            &json!({"action":{"action":"restore_configuration"}}),
            "fixture",
            false
        ),
        Err(Fault::Invalid)
    );
    for body in [&apply, &reload] {
        assert_eq!(validate(body, "fixture", true), Ok(()), "{body}");
    }
    assert_eq!(validate(&reload, HOST_RELOAD, true), Ok(()));
    assert_eq!(validate(&reload, HOST_RELOAD, false), Err(Fault::Forbidden));
    assert_eq!(validate(&apply, HOST_RELOAD, true), Err(Fault::Forbidden));

    for (body, field) in [(&apply, "desired_etag"), (&reload, "working_fingerprint")] {
        let mut draft = body.clone();
        draft.as_object_mut().unwrap().remove(field);
        assert_eq!(validate(&draft, "fixture", false), Ok(()), "{draft}");
        assert_eq!(
            validate(&draft, "fixture", true),
            Err(Fault::Invalid),
            "{draft}"
        );
    }

    let mut wrong_snapshot = apply.clone();
    wrong_snapshot["working_fingerprint"] = restore["working_fingerprint"].clone();
    assert_eq!(
        validate(&wrong_snapshot, "fixture", true),
        Err(Fault::Invalid)
    );
    let mut targeted_reload = reload.clone();
    targeted_reload["targets"] = json!([TARGET]);
    assert_eq!(
        validate(&targeted_reload, "fixture", true),
        Err(Fault::Invalid)
    );
    let mut wrong_restore = reload;
    wrong_restore["restore"] = json!("desired");
    assert_eq!(
        protected::validate_summary(&wrong_restore, 0, "fixture", true),
        Err(Fault::Invalid)
    );
    assert_eq!(
        validate(&wrong_restore, "fixture", true),
        Err(Fault::Invalid)
    );
}

#[test]
fn radio_maintenance_submissions_require_an_active_revision_and_target() {
    let complete = json!({
        "action":{"action":"radio_maintenance","operation":"get_mixer","target":"receive"},
        "targets":[TARGET], "expected_active_revision":"revision-1",
        "maintenance_lease":"/maintenance/fixture/"
    });
    assert_eq!(validate(&complete, "fixture", true), Ok(()));
    for (field, value) in [
        ("targets", json!([])),
        ("maintenance_lease", json!("maintenance/fixture/")),
        ("desired_etag", json!("revision-1")),
        ("restore", json!("unsupported")),
    ] {
        let mut invalid = complete.clone();
        invalid[field] = value;
        assert_eq!(
            validate(&invalid, "fixture", true),
            Err(Fault::Invalid),
            "{invalid}"
        );
    }
    let mut draft = complete;
    draft
        .as_object_mut()
        .unwrap()
        .remove("expected_active_revision");
    assert_eq!(validate(&draft, "fixture", false), Ok(()));
    assert_eq!(validate(&draft, "fixture", true), Err(Fault::Invalid));
}

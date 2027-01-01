use super::*;
use std::cell::Cell;

#[derive(Default)]
struct Fixture {
    sent: Cell<u32>,
    revoked: Cell<bool>,
    unavailable: Cell<bool>,
    replaced: Cell<bool>,
}
impl Services for Fixture {
    fn authorize(&self, _: &Identity) -> Result<Uuid> {
        if self.unavailable.get() {
            return Err("unavailable");
        }
        if self.replaced.get() {
            return Ok(Uuid::new_v4());
        }
        if self.revoked.get() {
            Err("forbidden")
        } else {
            Ok(Uuid::nil())
        }
    }
    fn query(&self, q: Call) -> Result<Value> {
        match q {
            Call::Run { .. } => {
                self.sent.set(self.sent.get() + 1);
                Ok(json!({"state":"running"}))
            }
            Call::Receipt { .. } => {
                Ok(json!({"state":"succeeded","result":{"invocation_id":"fresh"}}))
            }
            Call::Destination => {
                Ok(json!({"configuration":{"kind":"local"},"status":{"ready":true,"profiles":[]}}))
            }
            Call::Clock | Call::Services => Ok(json!({})),
            Call::Network { request } => Ok(json!({"action":request["action"]})),
            Call::Logs { path } if path == "Z29uZQ" => Err("missing"),
            Call::Logs { path } => Ok(json!({"path":path,"entries":[]})),
            Call::Backups => Ok(json!([])),
            Call::Packages => Ok(
                json!([{"package_id":"example:arm64","eligible":true,"candidate_version":"1.0"}]),
            ),
        }
    }
}
fn identity() -> Identity {
    Identity {
        issuer: "https://issuer.invalid".into(),
        subject: "user".into(),
        principal: "user+id".into(),
    }
}
fn put(path: &str, body: Value) -> Request {
    Request {
        path: path.into(),
        method: "PUT".into(),
        body: json!({"configuration":body}),
        create: true,
        etag: None,
    }
}
fn job(ledger: &Ledger) -> String {
    format!("operations/{}/{}/", ledger.boot, Uuid::new_v4())
}
fn intent(submit: bool) -> Value {
    json!({"action":{"action":"restart_controller"},"submitted":submit})
}

#[test]
fn package_jobs_queue_without_losing_authentication_or_overlapping_other_tasks() {
    let mut book = Ledger::new();
    let host = Fixture::default();
    book.refresh_if_due(20);
    book.refresh_if_due(919);
    assert!(book.entries.is_empty());
    book.refresh_if_due(920);
    assert_eq!(book.entries.len(), 1);
    let request = |action: Value| put(&job(&book), json!({"submitted":true,"action":action}));
    let upgrade = request(json!({"action":"upgrade_all_packages"}));
    let rollback = request(
        json!({"action":"rollback_package","package_id":"demo:amd64","candidate_version":"1.0"}),
    );
    let backup = request(json!({"action":"create_backup"}));
    for request in [upgrade, rollback] {
        assert_eq!(
            book.handle(&host, &identity(), &request, 920)
                .unwrap()
                .status,
            202
        );
    }
    book.refresh_if_due(1820);
    assert_eq!(book.entries.len(), 3);
    for i in 0..3 {
        assert_eq!(
            book.handle(&host, &identity(), &backup, 930).unwrap_err(),
            "busy"
        );
        book.dispatch(&host).unwrap();
        assert_eq!(book.entries[i].receipt["state"], "running");
        book.dispatch(&host).unwrap();
        assert_eq!(book.entries[i].receipt["state"], "succeeded");
    }
    book.refresh_if_due(1821);
    assert_eq!(book.entries.len(), 4);
    assert_eq!(host.sent.get(), 3);
}

#[test]
fn package_queue_honors_non_package_exclusion_and_manual_refresh_ownership() {
    let mut book = Ledger::new();
    let actor = Uuid::new_v4();
    let refresh = put(
        &job(&book),
        json!({"submitted":true,"action":{"action":"refresh_packages"}}),
    );
    let restart = put(&job(&book), intent(true));
    book.operation(&restart, &identity(), actor).unwrap();
    assert_eq!(
        book.operation(&refresh, &identity(), actor).unwrap_err(),
        "busy"
    );
    book.entries[0].receipt = json!({"state":"succeeded"});
    book.operation(&refresh, &identity(), actor).unwrap();
    assert!(!book.entries[1].automatic());
}

#[test]
fn update_filter_precedes_paging() {
    let rows = json!(
        (0..130)
            .map(|i| json!({"package_id":i.to_string(),"eligible":i >= 65}))
            .collect::<Vec<_>>()
    );
    let listing = contract::collection("packages/?updates=true", rows.clone(), true).unwrap();
    assert_eq!(listing.body["_embedded"]["item"][0]["package_id"], "65");
    let path = listing.body["_links"]["next"]["href"]
        .as_str()
        .unwrap()
        .strip_prefix(ROOT)
        .unwrap();
    assert!(path.contains("updates=true&page="));
    let tail = contract::collection(path, rows, true).unwrap();
    assert_eq!(tail.body["_embedded"]["item"][0]["package_id"], "129");
}

#[test]
fn frozen_submission_survives_lost_reply_restart_and_reauthorization() {
    let mut book = Ledger::new();
    let host = Fixture::default();
    let path = job(&book);
    let mut req = put(&path, intent(false));
    let first = book.handle(&host, &identity(), &req, 0).unwrap();
    assert_eq!(first.status, 201);
    assert_eq!(first.body["receipt"]["state"], "draft");
    req.method = "PATCH".into();
    req.body = json!([{"op":"replace","path":"/configuration/submitted","value":true}]);
    req.create = false;
    assert_eq!(
        book.handle(&host, &identity(), &req, 1).unwrap_err(),
        "precondition_required"
    );
    req.etag = Some("stale".into());
    assert_eq!(
        book.handle(&host, &identity(), &req, 1).unwrap_err(),
        "stale"
    );
    req.etag = Some(first.etag());
    let saved = book.handle(&host, &identity(), &req, 1).unwrap();
    assert_eq!(saved.status, 202);
    assert_eq!(
        book.handle(&host, &identity(), &req, 1).unwrap().body,
        saved.body
    );
    req.body = json!([]);
    assert_eq!(
        book.handle(&host, &identity(), &req, 1).unwrap_err(),
        "frozen"
    );
    req.etag = Some("stale".into());
    assert_eq!(
        book.handle(&host, &identity(), &req, 1).unwrap_err(),
        "frozen"
    );
    req.create = true;
    assert_eq!(
        book.handle(&host, &identity(), &req, 1).unwrap_err(),
        "stale"
    );
    assert_eq!(host.sent.get(), 0);
    host.unavailable.set(true);
    assert_eq!(book.dispatch(&host), Err("unavailable"));
    host.unavailable.set(false);
    book.dispatch(&host).unwrap();
    assert_eq!(host.sent.get(), 1);
    let mut restart: Ledger = serde_json::from_value(json!(book)).unwrap();
    restart.rotate();
    restart.dispatch(&host).unwrap();
    assert_eq!(host.sent.get(), 1);
    let receipt = restart
        .handle(&host, &identity(), &Request::get(&path), 5)
        .unwrap();
    assert_eq!(receipt.body["receipt"]["state"], "succeeded");
    let prior = job(&restart);
    restart
        .handle(&host, &identity(), &put(&prior, intent(true)), 6)
        .unwrap();
    host.replaced.set(true);
    restart.dispatch(&host).unwrap();
    assert_eq!(host.sent.get(), 1);
    host.replaced.set(false);
    assert_eq!(
        restart
            .handle(&host, &identity(), &Request::get(&prior), 7)
            .unwrap()
            .body["receipt"]["error"],
        "forbidden"
    );
}

#[test]
fn discovery_is_independent_and_requires_current_grants() {
    let mut book = Ledger::new();
    let host = Fixture::default();
    for resource in [
        "",
        "health/",
        "logs/",
        "network/",
        "clock/",
        "services/",
        "openapi.json",
        "packages/",
        "packages/example:arm64/",
        "backups/",
        "operations/",
        "backup-destination/",
        "backup-schedule/",
    ] {
        let req = Request::get(resource);
        let response = book.handle(&host, &identity(), &req, 0).unwrap();
        assert_eq!(response.status, 200);
        if resource == "openapi.json" {
            assert_eq!(response.body["openapi"], "3.1.0");
        } else {
            assert_eq!(
                response.body["_links"]["self"]["href"],
                format!("{ROOT}{resource}")
            );
        }
        host.revoked.set(true);
        assert_eq!(
            book.handle(&host, &identity(), &req, 0).unwrap_err(),
            "forbidden"
        );
        host.revoked.set(false);
    }
}
fn write(book: &mut Ledger, host: &Fixture, path: &str, body: Value) -> Result<Reply> {
    let current = book.handle(host, &identity(), &Request::get(path), 0)?;
    let mut req = put(path, body);
    req.create = false;
    req.etag = Some(current.etag());
    book.handle(host, &identity(), &req, 0)
}

#[test]
fn policy_and_claim_survive_reboot_without_replaying_or_requiring_the_editor() {
    let mut book = Ledger::default();
    let host = Fixture::default();
    book.tick(23).unwrap();
    let path = "backup-schedule/";
    assert_eq!(
        write(&mut book, &host, path, json!({"enabled":true,"at":"bad"})).unwrap_err(),
        "invalid_schedule"
    );
    let policy = json!({"enabled":true,"at":"every day at 00:00 in UTC"});
    let response = write(&mut book, &host, path, policy.clone()).unwrap();
    assert_eq!(response.body["status"]["timezone"], "UTC");
    assert_eq!(response.body["status"]["next_occurrence"], 86400);
    book.tick(0).unwrap();
    book.tick(30).unwrap();
    host.revoked.set(true);
    book.dispatch(&host).unwrap();
    book.rotate();
    book.dispatch(&host).unwrap();
    book.tick(40).unwrap();
    assert_eq!(host.sent.get(), 1);
    book.tick(86500).unwrap();
    assert_eq!(book.entries.len(), 1);
    book.tick(172800).unwrap();
    book.dispatch(&host).unwrap();
    book.dispatch(&host).unwrap();
    assert_eq!(host.sent.get(), 2);
    host.revoked.set(false);
    let mut off = policy.clone();
    off["enabled"] = json!(false);
    assert!(
        write(&mut book, &host, path, off).unwrap().body["status"]["next_occurrence"].is_null()
    );
    write(&mut book, &host, path, policy).unwrap();
    book.tick(172800).unwrap();
    assert_eq!(book.entries.len(), 3);
}

#[test]
fn switches_require_an_approved_target_and_reserve_a_receipt() {
    let mut book = Ledger::new();
    let host = Fixture::default();
    let path = "backup-destination/";
    let config = json!({"kind":"onedrive","profile":"work","path":"backups"});
    assert_eq!(
        write(&mut book, &host, path, config.clone()).unwrap_err(),
        "invalid_destination"
    );
    let mut current = host.query(Call::Destination).unwrap();
    current["status"]["profiles"] = json!([{"kind":"smb","profile":"other"},{"kind":"dropbox","profile":"work"},{"kind":"onedrive","profile":"work"}]);
    let mut set = put(path, config);
    set.create = false;
    set.etag = Some(
        book.destination(
            &Request::get(path),
            &identity(),
            Uuid::nil(),
            current.clone(),
        )
        .unwrap()
        .etag(),
    );
    let switched = book
        .destination(&set, &identity(), Uuid::nil(), current)
        .unwrap();
    assert_eq!(switched.status, 202);
    assert!(switched.body["_links"]["rpt:switch"]["href"].is_string());
    assert_eq!(
        write(&mut book, &host, path, json!({"kind":"local"})).unwrap_err(),
        "busy"
    );
    book.dispatch(&host).unwrap();
    book.dispatch(&host).unwrap();
    assert_eq!(
        write(&mut book, &host, path, json!({"kind":"local"}))
            .unwrap()
            .status,
        202
    );
}

#[test]
fn projections_and_receipt_conflicts_fail_without_mutation() {
    let mut book = Ledger::new();
    let host = Fixture::default();
    let send = |b: &mut Ledger, r: &Request| b.handle(&host, &identity(), r, 1);
    let gone = job(&book);
    send(&mut book, &put(&gone, intent(false))).unwrap();
    book.rotate();
    assert_eq!(
        send(&mut book, &Request::get(&gone)).unwrap_err(),
        "expired"
    );
    let path = job(&book);
    let mut req = put(&path, intent(false));
    req.create = false;
    assert_eq!(send(&mut book, &req).unwrap_err(), "precondition_required");
    req.method = "PATCH".into();
    assert_eq!(send(&mut book, &req).unwrap_err(), "missing");
    let other = job(&book);
    let mut other_draft = put(&other, intent(false));
    let tag = send(&mut book, &other_draft).unwrap().etag();
    other_draft.create = false;
    other_draft.etag = Some(tag);
    assert_eq!(send(&mut book, &other_draft).unwrap().status, 200);
    for invalid in [
        json!({"submitted":true}),
        json!({"action":{"action":"restore_backup"}}),
        json!({"action":{"action":"reboot_host","command":"bad"}}),
    ] {
        assert_eq!(
            send(&mut book, &put(&path, invalid)).unwrap_err(),
            "invalid"
        );
    }
    let upgrade = put(
        &path,
        json!({"submitted":true,"action":{"action":"upgrade_package","package_id":"foo:amd64","candidate_version":"1.2-1"}}),
    );
    let admitted = send(&mut book, &upgrade).unwrap();
    assert_eq!(send(&mut book, &upgrade).unwrap().body, admitted.body);
    assert_eq!(
        send(&mut book, &put(&path, intent(false))).unwrap_err(),
        "stale"
    );
    req.etag = Some(admitted.etag());
    assert_eq!(send(&mut book, &req).unwrap_err(), "frozen");
    other_draft.body = json!({"configuration":intent(true)});
    assert_eq!(send(&mut book, &other_draft).unwrap_err(), "busy");
    assert_eq!(
        book.operation(&req, &identity(), Uuid::new_v4())
            .unwrap_err(),
        "forbidden"
    );
    for patch in [
        json!([{"op":"add","path":"/_links","value":null}]),
        json!(vec![
            json!({ "op":"test","path":"/configuration","value":1});
            65
        ]),
        json!([{"op":"add","path":"/configuration","value":"x".repeat(65536)}]),
    ] {
        req.body = patch;
        assert_eq!(req.project(&Value::Null).unwrap_err(), "invalid");
    }
    assert_eq!(
        Request::get("").project(&Value::Null).unwrap_err(),
        "method"
    );
    let at_limit = job(&book);
    book.entries.clear();
    for _ in 0..LIMIT {
        let path = job(&book);
        send(&mut book, &put(&path, intent(false))).unwrap();
    }
    assert_eq!(
        send(&mut book, &put(&at_limit, intent(false))).unwrap_err(),
        "busy"
    );
}

#[test]
fn collection_revision_and_routes_have_distinct_protocol_errors() {
    let rows = json!(
        (0..67)
            .map(|i| json!({"package_id":format!("pkg-{i}:amd64"),"eligible":false}))
            .collect::<Vec<_>>()
    );
    let page = contract::collection("packages/", rows.clone(), true).unwrap();
    let next = page.body["_links"]["next"]["href"]
        .as_str()
        .unwrap()
        .strip_prefix(ROOT)
        .unwrap();
    assert_eq!(
        contract::collection(next, rows.clone(), true).unwrap().body["_embedded"]["item"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        contract::collection(next, json!([]), true).unwrap_err(),
        "stale"
    );
    assert_eq!(
        contract::collection("packages/id/?unexpected", rows, true).unwrap_err(),
        "invalid"
    );
    let backup = contract::collection("backups/x/", json!([{"backup_id":"x"}]), false).unwrap();
    assert!(backup.body["_links"]["rpt:restore"].is_object());
    let mut book = Ledger::new();
    for (method, path, code) in [
        ("GET", "backups/?unexpected", 422),
        ("GET", "packages/?page=old.64", 412),
        ("GET", "missing/", 404),
        ("PUT", "health/", 405),
        ("DELETE", "backup-schedule/", 405),
    ] {
        let mut req = Request::get(path);
        req.method = method.into();
        let e = book
            .handle(&Fixture::default(), &identity(), &req, 0)
            .unwrap_err();
        assert_eq!(Reply::error(e).status, code);
    }
    for (code, status) in [
        ("busy", 409),
        ("forbidden", 403),
        ("stale", 412),
        ("precondition_required", 428),
        ("unavailable", 503),
        ("media", 415),
        ("expired", 410),
        ("bad_request", 400),
        ("too_large", 413),
    ] {
        assert_eq!(Reply::error(code).status, status);
    }
    let schema = contract::schema();
    assert!(schema["components"]["schemas"]["Draft"].is_object());
    assert!(
        schema["paths"][format!("{ROOT}operations/{{boot_id}}/{{request_id}}/")]["patch"]
            .is_object()
    );
}
#[test]
fn cannot_queue_a_second_switch_during_recovery() {
    let mut book = Ledger::new();
    let current = json!({"configuration":{"kind":"local"},"status":{"pending":true}});
    let set = put("backup-destination/", json!({"kind":"local"}));
    assert_eq!(
        book.destination(&set, &identity(), Uuid::nil(), current)
            .unwrap_err(),
        "busy"
    );
}
#[test]
fn frequent_backups_cannot_permanently_consume_manual_request_capacity() {
    let mut book = Ledger::new();
    let host = Fixture::default();
    let path = job(&book);
    let mut draft = put(&path, intent(false));
    let tag = book.handle(&host, &identity(), &draft, 0).unwrap().etag();
    let manual = put(&job(&book), intent(true));
    book.handle(&host, &identity(), &manual, 0).unwrap();
    book.dispatch(&host).unwrap();
    book.dispatch(&host).unwrap();
    write(
        &mut book,
        &host,
        "backup-schedule/",
        json!({"enabled":true,"at":"every day at 00:00 in UTC"}),
    )
    .unwrap();
    for t in 0..(LIMIT + 20) as i64 {
        book.tick(86400 * t).unwrap();
        book.dispatch(&host).unwrap();
        book.dispatch(&host).unwrap();
    }
    assert!(book.entries.len() <= LIMIT + 2);
    assert_eq!(host.sent.get(), LIMIT as u32 + 21);
    assert_eq!(
        book.handle(&host, &identity(), &manual, 0).unwrap().body["receipt"]["state"],
        "succeeded"
    );
    draft.create = false;
    draft.etag = Some(tag);
    draft.body = json!({"configuration":intent(true)});
    assert_eq!(
        book.handle(&host, &identity(), &draft, 0).unwrap().status,
        202
    );
    assert_eq!(book.entries.last().unwrap().path(), path);
    book.entries.rotate_right(1);
    book.rotate();
    assert_eq!(book.entries.len(), LIMIT);
    book.dispatch(&host).unwrap();
    book.rotate();
    book.dispatch(&host).unwrap();
    let receipt = book
        .handle(&host, &identity(), &Request::get(&path), 0)
        .unwrap();
    assert_eq!(receipt.body["receipt"]["state"], "succeeded");
    assert_eq!(host.sent.get(), LIMIT as u32 + 22);
}

#[test]
fn log_lookup_preserves_missing_files_and_rejects_unrecognized_queries() {
    let mut ledger = Ledger::new();
    let host = Fixture::default();
    let read =
        |ledger: &mut Ledger, path| ledger.handle(&host, &identity(), &Request::get(path), 0);
    let reply = read(&mut ledger, "logs/?path=YXB0").unwrap();
    assert_eq!(reply.body["path"], "YXB0");
    assert_eq!(
        read(&mut ledger, "logs/?path=Z29uZQ").unwrap_err(),
        "missing"
    );
    assert_eq!(
        read(&mut ledger, "logs/?other=test").unwrap_err(),
        "invalid"
    );
}

#[test]
fn network_changes_require_current_state_and_never_enter_job_history() {
    let host = Fixture::default();
    let mut ledger = Ledger::new();
    let scan = Request::get("network/?scan=true");
    let found = ledger.handle(&host, &identity(), &scan, 0).unwrap();
    assert_eq!(found.body["action"], "scan");
    let rejected = Request::get("network/?scan=maybe");
    assert_eq!(
        ledger.handle(&host, &identity(), &rejected, 0).unwrap_err(),
        "invalid"
    );
    let operation = json!({"action":"connect","id":Uuid::new_v4(),"device":"wlan0"});
    let mut stale = put("network/", operation.clone());
    stale.etag = Some("stale".into());
    assert_eq!(
        ledger.handle(&host, &identity(), &stale, 0).unwrap_err(),
        "stale"
    );
    assert_eq!(
        write(&mut ledger, &host, "network/", json!({"action":"scan"})).unwrap_err(),
        "invalid"
    );
    assert_eq!(
        write(&mut ledger, &host, "network/", operation)
            .unwrap()
            .body["action"],
        "connect"
    );
    assert!(ledger.entries.is_empty());
}

#[test]
fn time_changes_validate_before_admission() {
    let host = Fixture::default();
    let mut ledger = Ledger::new();
    let mut action =
        json!({"action":"configure_clock","ntp":true,"pool":"pool.ntp.org","timezone":"UTC"});
    let path = job(&ledger);
    let mut admit = |action| {
        ledger.handle(
            &host,
            &identity(),
            &put(&path, json!({"submitted":true,"action":action})),
            0,
        )
    };
    assert_eq!(admit(action.clone()).unwrap().status, 202);
    action["timezone"] = json!("--help");
    let mut blank = Ledger::new();
    let path = job(&blank);
    let submitted = put(&path, json!({"submitted":true,"action":action}));
    assert_eq!(
        blank.handle(&host, &identity(), &submitted, 0).unwrap_err(),
        "invalid_clock"
    );
    assert!(blank.entries.is_empty());
}

//! Actual store and mTLS regressions for mutable dependencies and typed response contracts.
use super::*;
mod account_profile;
mod equipment_inventory;
mod live_status;
mod maintenance;
mod native;
mod station;
use crate::management::{ManagedStore, ProfileInputs};
use rpt_advanced_core::config::resources::profiles::equipment::InterfaceCapability;
use rptadv_peer_support::https::CoordinatorInbox;

const SITE_PATH: &str = "/api/v1/configuration/site/";
const PORTS: &str = "/api/v1/configuration/ports/";
const DESIRED: &str = "/api/v1/status/desired/";
const STORAGE: &str = "/api/v1/status/storage/";
const CASE: &str = "RPTADV_HAL_REVIEW_CASE";

#[test]
fn authenticated_review_regressions() {
    let mut failed = Vec::new();
    for case in [
        "restore",
        "reload",
        "echo",
        "audio",
        "equipment-devices",
        "account-profile",
        "mailbox-plaintext-pin",
        "operation-contention",
        "full-operation-ledger",
        "uncertain-draft-submission",
        "host-reload-lost-confirmation",
        "shutdown-pending-save",
        "single-port-mode",
        "legacy-multiport-mode",
        "schemas",
        "speech-voices",
        "event-timezones",
        "command-message-dependencies",
        "message-sound-upload",
        "recorded-announcement-retention",
        "live-status",
        "snapshot-paging",
        "maintenance-lease",
        "poll",
        "native-runtime",
        "native-site-zero",
        "native-site-views",
        "native-site-fence",
        "native-site-fault-reload",
        "native-site-resume-uncertain",
        "native-site-claim-release",
        "native-site-output-override",
        "native-site-alarm-zero",
        "native-site-alarm-live",
        "native-site-action-fault",
        "native-site-ptt-silence",
        "native-cold",
        "native-reopen",
        "native-preview-orphan",
        "native-preview-committed",
        "native-two-live",
        "native-confirm",
        "native-confirm-failure",
        "native-remove",
        "native-disable",
        "native-stop",
        "native-inspection-registered",
        "inspection-r1",
        "inspection-after-reconciliation",
        "native-bookkeeping",
        "native-repair",
        "native-new-fault",
        "native-local",
        "managed-bootstrap",
        "managed-maintenance",
        "managed-offline-first",
        "managed-backup-first",
        "managed-migrate-radio-interface",
        "public-pending-backup",
        "station-keyboard",
        "station-serial",
        "station-invalid",
        "station-sparse-keyboard",
        "station-invalid-serial",
        "station-source-fallback",
    ] {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(CASE, case)
            .status()
            .unwrap();
        if !status.success() {
            failed.push(case);
        }
    }
    assert!(failed.is_empty(), "review cases failed {failed:?}");
}

#[test]
fn corrected_reload_requires_a_settled_publication_and_known_rollback() {
    let (_fixture, store) = Fixture::new();
    let guard = store.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    first(&tx);
    let selected = tx.inspect().unwrap();
    let (manifest, bytes) = prepared("second");
    let site = SITE.parse().unwrap();
    tx.commit(
        Admission::Save {
            state: selected.digest,
        },
        &tx.inventory().unwrap(),
        &manifest,
        &[(site, &bytes)],
        "88010a36-0761-47ce-9205-e817111530fd".parse().unwrap(),
    )
    .unwrap();
    let (next, bytes) = prepared("third");
    let reject = |reload: bool| {
        let selected = tx.inspect().unwrap();
        let working = tx.inventory().unwrap();
        let admission = if reload {
            Admission::Reload {
                state: selected.digest,
                working: digest(&working),
            }
        } else {
            Admission::Save {
                state: selected.digest,
            }
        };
        let result = tx.commit(
            admission,
            &working,
            &next,
            &[(site, &bytes)],
            "49ec3915-0dda-45fe-af75-d7e6185674cb".parse().unwrap(),
        );
        assert_eq!(result, Err(TransactionError::Conflict));
        assert_eq!(tx.inspect().unwrap().digest, selected.digest);
    };
    reject(true); // Journal is selected.
    tx.reconcile().unwrap();
    reject(true); // Owner decision is still pending.
    tx.record_activation(&tx.inspect().unwrap(), Activation::RecoveryRequired)
        .unwrap();
    reject(true); // Rollback has not been confirmed.
    tx.record_activation(&tx.inspect().unwrap(), Activation::Failed)
        .unwrap();
    reject(false); // Ordinary authoring still requires confirmed adoption.
}

struct Stop<'a>(&'a AtomicBool);
impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct Scenario<'a> {
    fixture: &'a Fixture,
    listener: &'a Listener,
    inbox: &'a mut CoordinatorInbox,
    client: &'a Client<'a>,
}

impl Scenario<'_> {
    fn serve<T>(
        &mut self,
        inputs: ProfileInputs,
        run: impl FnOnce(&Client<'_>, &RuntimeFixture) -> T,
    ) -> T {
        let store = self.fixture.managed_store().unwrap();
        self.serve_with_store(store, inputs, run)
    }

    fn serve_with_store<T>(
        &mut self,
        store: Arc<ManagedStore>,
        inputs: ProfileInputs,
        run: impl FnOnce(&Client<'_>, &RuntimeFixture) -> T,
    ) -> T {
        let rt = Arc::new(RuntimeFixture::default());
        let app = Coordinator::with_profile_inputs(
            store,
            KeyId::new("example").unwrap(),
            "/api/v1",
            rt.clone(),
            Arc::new(inputs),
        )
        .unwrap();
        let stopping = AtomicBool::new(false);
        thread::scope(|s| {
            s.spawn(|| {
                while !stopping.load(Ordering::Acquire) {
                    if !app.poll_listener(self.listener, self.inbox) {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            });
            let _stop = Stop(&stopping);
            run(self.client, &rt)
        })
    }
}

fn inputs() -> ProfileInputs {
    ProfileInputs {
        messages: rpt_advanced_core::messages::InstalledMessageSources::capture(),
        interfaces: BTreeMap::new(),
    }
}
fn edit(client: &Client<'_>, method: &str, path: &str, body: Value) -> Reply {
    let result = client.edit(method, path, Some(&body));
    assert_eq!(
        result.code,
        if method == "POST" { 201 } else { 202 },
        "{method} {path} {}",
        result.body
    );
    client.ready();
    result
}
fn put(client: &Client<'_>, path: &str, fields: Value) {
    edit(client, "PUT", path, json!({"configuration":fields}));
}
fn port(client: &Client<'_>) -> String {
    first_edit(
        client,
        "POST",
        PORTS,
        json!({"key":"radio","configuration":{
            "name":"Radio","inherit_from":"site","enabled":false
        }}),
    )
    .headers["location"]
        .clone()
}

/// The published active revision can precede release of the cold-start writer.
fn first_edit(client: &Client<'_>, method: &str, path: &str, request: Value) -> Reply {
    let validator = client.etag(path);
    let expected = if method == "POST" { 201 } else { 202 };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let reply = client.send(method, path, Some(("If-Match", &validator)), Some(&request));
        if reply.code == expected {
            client.ready();
            return reply;
        }
        assert!(
            reply.code == 409 && reply.body["error"] == "conflict" && Instant::now() < deadline,
            "first {method} {path} returned {} {}",
            reply.code,
            reply.body
        );
        assert_eq!(
            client.etag(path),
            validator,
            "an unrelated edit changed the cold-start fixture at {path}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn effective(path: &str) -> String {
    path.replacen("/configuration/", "/effective/", 1)
}
fn operation(client: &Client<'_>, body: Value) -> Reply {
    let operations = client.get("/api/v1/operations/");
    assert_eq!(operations.code, 200, "{}", operations.body);
    let boot = operations.body["boot_id"]
        .as_str()
        .expect("current boot identity");
    let uuid = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
    client.send(
        "PUT",
        &format!("/api/v1/operations/{boot}/{uuid}/"),
        Some(("If-None-Match", "*")),
        Some(&json!({"configuration":body})),
    )
}
fn single_port_mode(client: &Client<'_>, runtime: &RuntimeFixture) {
    use rpt_advanced_core::config::resources::ResourceWarning;

    let mode = |path: &str, fields: &str| client.get(path).body[fields]["multiport"].clone();
    assert_eq!(mode(SITE_PATH, "configuration"), false);
    assert_eq!(mode(&effective(SITE_PATH), "effective"), false);

    let create = |key, profile| {
        json!({"key":key,"configuration":{
            "name":key,"inherit_from":"site","enabled":false,"factory_profile":profile
        }})
    };
    let first =
        edit(client, "POST", PORTS, create("radio", "unknown-profile")).headers["location"].clone();
    let inspect = |port: &str, settle_ms| {
        let doc = client.get(port).body;
        assert!(doc["configuration"].get("factory_profile").is_none());
        let signaling = client.get(&format!("{port}tx/signaling/")).body;
        assert_eq!(
            signaling["configuration"]["ptt"]["timing"]["settle_ms"],
            settle_ms
        );
        doc["id"].as_str().unwrap().to_owned()
    };
    let first_id = inspect(&first, 0);
    let resource = first_id.parse().unwrap();
    assert!(
        runtime
            .resource_warnings
            .lock()
            .unwrap()
            .iter()
            .any(|warning| {
                warning.resource.id == resource
                    && warning.warning == ResourceWarning::InvalidValue("factory_profile")
            })
    );

    let another = create("other", "sa818-simplex");
    assert_eq!(client.edit("POST", PORTS, Some(&another)).code, 409);
    assert_eq!(client.edit("DELETE", &first, None).code, 409);
    let empty = json!([{"op":"replace","path":"/configuration/members","value":[]}]);
    assert_eq!(client.edit("PATCH", PORTS, Some(&empty)).code, 409);

    let toggle =
        |enabled| json!([{"op":"replace","path":"/configuration/multiport","value":enabled}]);
    edit(client, "PATCH", SITE_PATH, toggle(true));
    assert_eq!(mode(SITE_PATH, "configuration"), true);
    let second = edit(client, "POST", PORTS, another).headers["location"].clone();
    let second_id = inspect(&second, 750);
    let membership =
        |members| json!([{"op":"replace","path":"/configuration/members","value":members}]);
    let saved_order = client.get(PORTS).body["configuration"]["members"].clone();
    assert_eq!(saved_order, json!([first_id, second_id]));
    let noncanonical = membership([second_id.clone(), first_id.replace('-', "")]);
    assert_eq!(client.edit("PATCH", PORTS, Some(&noncanonical)).code, 422);
    assert_eq!(
        client.get(PORTS).body["configuration"]["members"],
        saved_order
    );
    let order = [second_id, first_id];
    edit(client, "PATCH", PORTS, membership(order.clone()));
    assert_eq!(
        client.get(PORTS).body["configuration"]["members"],
        json!(order)
    );
    assert_eq!(
        client.edit("PATCH", SITE_PATH, Some(&toggle(false))).code,
        409
    );
    assert_eq!(client.get(&first).code, 200);
    assert_eq!(client.get(&second).code, 200);

    assert_eq!(client.edit("DELETE", &second, None).code, 202);
    client.ready();
    edit(client, "PATCH", SITE_PATH, toggle(false));
    assert_eq!(mode(SITE_PATH, "configuration"), false);
    assert_eq!(client.get(&first).code, 200);
    assert_eq!(client.edit("DELETE", &first, None).code, 409);
}

fn legacy_multiport_mode(scenario: &mut Scenario<'_>) {
    use crate::management::graph::{Graph, fresh};
    use rpt_advanced_core::config::resources::PortKey;

    let (first, second) = {
        // Publish the sparse two-port selection a controller predating the toggle could write.
        let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
        let guard = files.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        let selected = tx.inspect().unwrap();
        let mut graph = Graph::selected(&selected.desired);
        let site = ResourceScope::Site(SITE.parse().unwrap());
        let metadata = graph.ensure_section(site, ResourceKind::Metadata).unwrap();
        let fields = json!({
            "name":"Relay site", "inherit_from":null, "callsign":"N0SITE", "language":"fr-CA"
        });
        graph
            .replace(metadata, fields.as_object().unwrap().clone())
            .unwrap();
        let ports = ["radio one", "radio two"].map(|key| {
            let port = graph
                .create(site, ResourceKind::Metadata, Some(PortKey::new(key)))
                .unwrap();
            graph
                .replace(
                    port,
                    json!({"name":key,"inherit_from":"site","enabled":false})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .unwrap();
            format!("{PORTS}{}/", port.id)
        });
        let revision = fresh().unwrap();
        let manifest = graph.manifest(revision).unwrap();
        tx.commit(
            Admission::Save {
                state: selected.digest,
            },
            &tx.inventory().unwrap(),
            &manifest,
            &graph.changed(),
            fresh().unwrap(),
        )
        .unwrap();
        tx.reconcile().unwrap();
        tx.record_activation(&tx.inspect().unwrap(), Activation::Confirmed)
            .unwrap();
        (ports[0].clone(), ports[1].clone())
    };

    let working = scenario.fixture.0.join("working/site/metadata.json");
    scenario.serve(inputs(), |client, _| {
        assert_eq!(
            client.get(SITE_PATH).body["configuration"]["multiport"],
            true
        );
        assert_eq!(client.edit("DELETE", &second, None).code, 202);
        client.ready();
        assert_eq!(
            client.get(SITE_PATH).body["configuration"]["multiport"],
            true
        );
        assert_eq!(client.get(&first).code, 200);
        let stored: Value = serde_json::from_slice(&fs::read(&working).unwrap()).unwrap();
        assert_eq!(stored["configuration"]["multiport"], true);
        assert_eq!(stored["configuration"]["callsign"], "N0SITE");
        assert_eq!(stored["configuration"]["language"], "fr-CA");
    });

    scenario.serve(inputs(), |client, _| {
        let site = client.get(SITE_PATH);
        let authored = client.get(&first);
        let inherited = client.get(&effective(&first));
        for reply in [&site, &authored, &inherited] {
            assert_eq!(reply.code, 200);
        }
        for (field, value) in [("callsign", "N0SITE"), ("language", "fr-CA")] {
            assert_eq!(site.body["configuration"][field], value);
            assert!(authored.body["configuration"].get(field).is_none());
            assert_eq!(inherited.body["effective"][field], value);
        }
    });
}

fn host_reload_lost_confirmation(fixture: &Fixture) {
    let key = KeyId::new("example").unwrap();
    let runtime = Arc::new(RuntimeFixture::default());
    runtime.hold.store(true, Ordering::Release);
    let app = Coordinator::with_profile_inputs(
        fixture.managed_store().unwrap(),
        key.clone(),
        "/api/v1",
        Arc::clone(&runtime),
        Arc::new(inputs()),
    )
    .unwrap();
    let mut reload = app.host_reload();
    reload.begin().unwrap();
    assert_eq!(reload.begin(), Err(Fault::Conflict));
    assert_eq!(reload.poll(), Ok(false));

    let until = Instant::now() + Duration::from_secs(8);
    let (revision, confirmation) = loop {
        if let Some(pending) = runtime.terminal.lock().unwrap().take() {
            break pending;
        }
        assert!(Instant::now() < until, "runtime never received the reload");
        thread::sleep(Duration::from_millis(2));
    };
    drop(confirmation);
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        let result = reload.poll();
        if result != Ok(false) {
            assert_eq!(result, Err(Fault::DurabilityUnknown));
            break;
        }
        assert!(
            Instant::now() < until,
            "reload never reported the lost confirmation"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(reload.poll(), Ok(true));
    assert!(
        runtime
            .inhibit_history
            .lock()
            .unwrap()
            .contains(&(Some(revision.clone()), Fault::DurabilityUnknown))
    );
    drop(app);
    let files = WorkingFiles::open(&fixture.0).unwrap();
    let guard = files.try_edit().unwrap();
    let state = Transaction::new(&guard, LIMITS)
        .with_write_key(&key)
        .inspect()
        .unwrap()
        .state;
    assert_eq!(state.desired.revision.as_str(), revision);
    assert_eq!(state.activation, Activation::RecoveryRequired);
    assert_eq!(state.last_known_good.unwrap().revision.as_str(), "first");
}

fn shutdown_pending_save(scenario: &mut Scenario<'_>) {
    let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
    let (backup, revision, last_good) = scenario.serve(inputs(), |client, runtime| {
        let health = client.get("/api/v1/health/");
        let last_good = health.body["status"]["last_known_good"]
            .as_str()
            .unwrap()
            .to_owned();
        runtime.hold.store(true, Ordering::Release);
        let edit = client.edit(
            "PUT",
            SITE_PATH,
            Some(&json!({"configuration":{
                "name":"Pending site","inherit_from":null
            }})),
        );
        assert_eq!(edit.code, 202, "{}", edit.body);
        let revision = edit.body["desired_revision"].as_str().unwrap().to_owned();
        assert_ne!(revision, last_good);
        // The reader keeps its snapshot guard until the coordinator has stopped.
        (files.try_edit().unwrap(), revision, last_good)
    });
    let state = Transaction::new(&backup, LIMITS).inspect().unwrap().state;
    assert_eq!(state.activation, Activation::Pending);
    assert_eq!(state.desired.revision.as_str(), revision);
    assert_eq!(state.last_known_good.unwrap().revision.as_str(), last_good);
    drop(backup);

    scenario.serve(inputs(), |client, _| {
        let health = client.get("/api/v1/health/");
        assert_eq!(health.code, 200);
        assert_eq!(health.body["status"]["storage"], "interrupted");
        assert!(health.body["status"]["active_revision"].is_null());
        assert_eq!(
            client.get(SITE_PATH).body["configuration"]["name"],
            "Pending site"
        );
        let receipt = operation(
            client,
            json!({"submitted":true,
                "action":{"action":"apply_configuration"}, "desired_etag":client.etag(DESIRED)
            }),
        );
        assert_eq!(
            receipt.body["receipt"]["state"], "completed",
            "{}",
            receipt.body
        );
        client.ready();
        let confirmed = client.get("/api/v1/health/");
        assert_eq!(confirmed.body["status"]["active_revision"], revision);
        assert_eq!(confirmed.body["status"]["last_known_good"], revision);
    });
}

fn uncertain_draft_submission(scenario: &mut Scenario<'_>) {
    let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
    scenario.serve(inputs(), |client, runtime| {
        put(
            client,
            SITE_PATH,
            json!({"name":"Receipt recovery","inherit_from":null}),
        );
        let listing = client.get("/api/v1/operations/");
        assert_eq!(listing.code, 200);
        let boot = listing.body["boot_id"].as_str().unwrap();
        let id = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
        let path = format!("/api/v1/operations/{boot}/{id}/");
        let draft = json!({"configuration": {
            "submitted": false, "action": {"action": "apply_configuration"},
            "desired_etag": client.etag(DESIRED)
        }});
        let attempts = runtime.adoptions.load(Ordering::Acquire);
        runtime.fail_admission.store(true, Ordering::Release);
        let create = client.send("PUT", &path, Some(("If-None-Match", "*")), Some(&draft));
        assert_eq!(
            (create.code, create.body["error"].as_str()),
            (503, Some("durability_unknown"))
        );
        let saved = client.get(&path);
        assert_eq!(saved.code, 200);
        assert_eq!(saved.body["receipt"]["state"], "draft");
        let etag = &saved.headers["etag"];
        let read_bytes = || {
            files
                .try_edit()
                .unwrap()
                .read_operations(1 << 20)
                .unwrap()
                .unwrap()
        };
        let predecessor = read_bytes();

        let submit = json!([{"op":"replace","path":"/configuration/submitted","value":true}]);
        let retry = || client.send("PATCH", &path, Some(("If-Match", etag)), Some(&submit));
        runtime.fail_admission.store(true, Ordering::Release);
        let failure = retry();
        assert_eq!(
            (failure.code, failure.body["error"].as_str()),
            (503, Some("durability_unknown"))
        );
        let uncertain = client.get(&path);
        assert_eq!(uncertain.code, 200);
        assert_eq!(uncertain.body["receipt"]["state"], "indeterminate");

        // An uncertain directory sync can leave the preceding durable draft visible.
        let renamed = read_bytes();
        assert_ne!(renamed, predecessor);
        files
            .try_edit()
            .unwrap()
            .replace_operations(Some(&artifact_sha256(&renamed)), &predecessor, 1 << 20)
            .unwrap();
        let replay = retry();
        assert_eq!(replay.code, 200, "{}", replay.body);
        assert_eq!(replay.body, uncertain.body);

        let whole = json!({"configuration": uncertain.body["configuration"]});
        let recreate = client.send("PUT", &path, Some(("If-None-Match", "*")), Some(&whole));
        assert_eq!(
            (recreate.code, recreate.body["error"].as_str()),
            (428, Some("precondition_required"))
        );
        assert_eq!(read_bytes(), predecessor);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), attempts);
    });
}

fn full_operation_ledger(scenario: &mut Scenario<'_>) {
    let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
    scenario.serve(inputs(), |client, _| {
        put(
            client,
            SITE_PATH,
            json!({"name":"Receipt capacity","inherit_from":null}),
        );
        let index = "/api/v1/operations/";
        let listing = client.get(index);
        let boot = listing.body["boot_id"].as_str().unwrap();
        let path =
            |boot: &str, id: usize| format!("{index}{boot}/fe100000-0000-4000-8000-{id:012x}/");
        let draft = json!({"configuration":{"submitted":false}});
        let create = |id| {
            client.send(
                "PUT",
                &path(boot, id),
                Some(("If-None-Match", "*")),
                Some(&draft),
            )
        };
        assert_eq!(create(1).code, 200);

        // Seed the boundary from the actual stored draft in one guarded write.
        // The same request UUID was also used during a previous boot.
        let past = "fe200000-0000-4000-8000-000000000001";
        {
            let guard = files.try_edit().unwrap();
            let bytes = guard.read_operations(4 << 20).unwrap().unwrap();
            let mut ledger: Value = serde_json::from_slice(&bytes).unwrap();
            let rows = ledger["requests"].as_array_mut().unwrap();
            assert_eq!(rows.len(), 1);
            let sample = rows[0].clone();
            for id in 2..=256 {
                let mut row = sample.clone();
                row["request"] = json!(format!("fe100000-0000-4000-8000-{id:012x}"));
                row["version"] = json!(format!("fe300000-0000-4000-8000-{id:012x}"));
                row["actor"] = json!("apache");
                if id == 256 {
                    row["boot"] = json!(past);
                }
                rows.push(row);
            }
            let seeded = serde_json::to_vec(&ledger).unwrap();
            guard
                .replace_operations(Some(&artifact_sha256(&bytes)), &seeded, 4 << 20)
                .unwrap();
        }
        let last = create(256);
        assert_eq!(last.code, 200, "{}", last.body);
        assert_eq!(last.body["receipt"]["state"], "draft");
        assert_eq!(client.get(&path(past, 256)).code, 200);
        let before = client.get(index);
        assert_eq!(before.body["_links"]["item"].as_array().unwrap().len(), 257);
        let full = create(257);
        assert_eq!(
            (full.code, full.body["error"].as_str()),
            (409, Some("conflict"))
        );
        assert_eq!(client.get(&path(boot, 257)).code, 404);

        let edit = json!([{
            "op": "add", "path": "/configuration/action",
            "value": {"action": "set_transmit_inhibit", "enabled": true}
        }]);
        let other = path(boot, 2);
        let other_draft = client.get(&other);
        let refused = client.send(
            "PATCH",
            &other,
            Some(("If-Match", &other_draft.headers["etag"])),
            Some(&edit),
        );
        assert_eq!(
            (refused.code, refused.body["error"].as_str()),
            (403, Some("forbidden"))
        );
        assert_eq!(client.get(&other).body, other_draft.body);
        let own = path(boot, 1);
        let changed = client.edit("PATCH", &own, Some(&edit));
        assert_eq!(changed.code, 200, "{}", changed.body);
        assert_eq!(changed.body["receipt"]["state"], "draft");
        assert_eq!(changed.body["configuration"]["action"], edit[0]["value"]);
        assert_eq!(client.get(&own).body, changed.body);
        assert_eq!(client.get(index).body, before.body);
    });
}

fn operation_contention(scenario: &mut Scenario<'_>) {
    let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
    scenario.serve(inputs(), |client, runtime| {
        let operations = client.get("/api/v1/operations/");
        assert_eq!(operations.code, 200);
        let boot = operations.body["boot_id"].as_str().unwrap();
        let request = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
        let path = format!("/api/v1/operations/{boot}/{request}/");
        let body = json!({"configuration":{
            "submitted":true,
            "expected_active_revision":"retired-active-revision",
            "targets":[SITE],
            "action":{"action":"execute_dtmf","digits":"*70#"}
        }});
        let submit = || client.send("PUT", &path, Some(("If-None-Match", "*")), Some(&body));

        for (condition, code, error) in [
            (None, 428, "precondition_required"),
            (
                Some(("If-None-Match", "\"stale\"")),
                412,
                "precondition_failed",
            ),
        ] {
            let refused = client.send("PUT", &path, condition, Some(&body));
            assert_eq!(refused.code, code, "{}", refused.body);
            assert_eq!(refused.body["error"], error);
        }
        assert_eq!(client.get(&path).code, 404);

        let guard = files.try_edit().unwrap();
        let busy = submit();
        assert_eq!(
            (busy.code, busy.body["error"].as_str()),
            (503, Some("unavailable"))
        );
        assert_eq!(client.get(&path).code, 404);
        drop(guard);

        runtime.hold.store(true, Ordering::Release);
        let change = client.edit(
            "PUT",
            SITE_PATH,
            Some(&json!({"configuration":{"name":"Held adoption","inherit_from":null}})),
        );
        assert_eq!(change.code, 202, "{}", change.body);
        let writer_busy = submit();
        let revision = runtime.confirm_pending();
        client.ready();
        assert_eq!(
            (writer_busy.code, writer_busy.body["error"].as_str()),
            (503, Some("unavailable"))
        );
        assert_eq!(client.get(&path).code, 404);

        let conflict = submit();
        assert_eq!(
            (conflict.code, conflict.body["error"].as_str()),
            (409, Some("conflict"))
        );
        let draft = json!({"configuration":{
            "action":{"action":"set_transmit_inhibit","enabled":true},
            "expected_active_revision":revision
        }});
        let created = client.send("PUT", &path, Some(("If-None-Match", "*")), Some(&draft));
        assert_eq!(created.code, 200, "{}", created.body);
        let original = client.get(&path);
        let tag = &original.headers["etag"];
        let apply = json!({"action":"apply_configuration"});
        let adoptions = runtime.adoptions.load(Ordering::Acquire);
        for (field, value) in [
            ("/configuration/action/action", json!("apply_configuration")),
            ("/configuration/action", apply.clone()),
        ] {
            let edit = json!([{"op":"replace","path":field,"value":value}]);
            let refused = client.send("PATCH", &path, Some(("If-Match", tag)), Some(&edit));
            assert_eq!(refused.code, 422, "{}", refused.body);
            let unchanged = client.get(&path);
            assert_eq!(unchanged.body, original.body);
            assert_eq!(&unchanged.headers["etag"], tag);
        }
        let submit = json!([
            {"op":"replace","path":"/configuration/action","value":apply},
            {"op":"remove","path":"/configuration/expected_active_revision"},
            {"op":"add","path":"/configuration/desired_etag","value":client.etag(DESIRED)},
            {"op":"replace","path":"/configuration/submitted","value":true}
        ]);
        let receipt = client.send("PATCH", &path, Some(("If-Match", tag)), Some(&submit));
        assert_eq!(receipt.code, 200, "{}", receipt.body);
        assert_eq!(receipt.body["receipt"]["state"], "completed");
        assert_eq!(client.get(&path).body, receipt.body);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions + 1);
        assert_eq!(runtime.dispatched.load(Ordering::Acquire), 0);
    });
}

fn recover(client: &Client<'_>, action: &str, target: &str) -> Reply {
    let mut body = json!({"submitted":true,"action":{"action":action},"desired_etag":client.etag(DESIRED),"working_fingerprint":client.get(STORAGE).body["working_fingerprint"]});
    if action == "restore_configuration" {
        body["restore"] = json!(target);
    }
    operation(client, body)
}

fn recovery(s: &mut Scenario<'_>, restore: bool) {
    let (port_id, port_path) = s.serve(inputs(), |client, _| {
        let loc = port(client);
        (
            client.get(&loc).body["id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
            loc,
        )
    });
    let mut available = inputs();
    available.interfaces.insert(
        (
            rpt_advanced_core::config::resources::candidate::ResourceKind::Sensor,
            port_id,
            "/gpio/pins/1".into(),
        ),
        InterfaceCapability::Number,
    );
    let (sensor_id,sensor_path)=s.serve(available,|client,rt|{
        let lkg=client.get(DESIRED).body["desired_revision"].clone();
        rt.rollback.store(true,Ordering::Release);
        let sensor=client.edit("POST",&format!("{SITE_PATH}sensors/"),Some(&json!({"key":"meter","configuration":{"enabled":true,"source":{"type":"interface","node":"radio","property":"/gpio/pins/1"}}})));
        assert_eq!(sensor.code,201,"{}",sensor.body);
        let until=Instant::now()+Duration::from_secs(8);
        while client.get("/api/v1/health/").body["status"]["historical_activation"]!="failed"{assert!(Instant::now()<until);thread::sleep(Duration::from_millis(4));}
        assert_eq!(client.get("/api/v1/status/last-known-good/").body["last_known_good"],lkg);
        let location=sensor.headers["location"].clone();
        (location.trim_end_matches('/').rsplit('/').next().unwrap().to_owned(),location)
    });
    let root = s.fixture.0.clone();
    let before = crate::management::FULL_PREPARATIONS.load(Ordering::Relaxed);
    s.serve(inputs(), |client, rt| {
        assert!(
            crate::management::FULL_PREPARATIONS.load(Ordering::Relaxed) > before,
            "changed inputs require fresh preparation"
        );
        assert!(rt.inhibits.load(Ordering::Acquire) > 0);
        assert_eq!(client.get(&effective(&sensor_path)).code, 503);
        let tag = client.etag(DESIRED);
        assert!(
            client.get(STORAGE).body["working_fingerprint"].is_string(),
            "verified working state"
        );
        let selector = fs::read(root.join("state.json")).unwrap();
        let invalid = recover(
            client,
            if restore {
                "restore_configuration"
            } else {
                "reload_configuration"
            },
            "desired",
        );
        assert_eq!(invalid.code, 409, "{}", invalid.body);
        assert_eq!(fs::read(root.join("state.json")).unwrap(), selector);
        assert_eq!(client.etag(DESIRED), tag);
        assert_eq!(rt.adoptions.load(Ordering::Acquire), 0);
        if !restore {
            fs::remove_file(root.join(format!("working/site/sensors/{sensor_id}.json"))).unwrap();
        }
        let accepted = recover(
            client,
            if restore {
                "restore_configuration"
            } else {
                "reload_configuration"
            },
            "last_known_good",
        );
        assert_eq!(
            accepted.body["receipt"]["state"], "completed",
            "{}",
            accepted.body
        );
        client.ready();
        assert_eq!(rt.adoptions.load(Ordering::Acquire), 1);
        assert!(rt.prepared_credentials.load(Ordering::Acquire) > 0);
        assert!(rt.final_inspections.load(Ordering::Acquire) > 0);
        assert_eq!(client.get(&port_path).code, 200);
        assert_eq!(client.get(&sensor_path).code, 404);
        assert!(
            rt.prepared_domain.lock().unwrap().upgrade().is_some(),
            "recovery views must retain the exact prepared runtime domain"
        );
    });
}

fn echo(client: &Client<'_>, rt: &RuntimeFixture) {
    let port = port(client);
    let site_messages = format!("{SITE_PATH}telemetry/messages/");
    let msg = edit(
        client,
        "POST",
        &site_messages,
        json!({"key":"hal-status","configuration":{"content":"READY"}}),
    )
    .headers["location"]
        .clone();
    let defaults = format!("{SITE_PATH}protocol-defaults/echolink/");
    put(
        client,
        &defaults,
        json!({"status_message":"{ hal-status }","enabled":false}),
    );
    let site_proxy = format!("{defaults}proxy/");
    let empty = client.get(&effective(&site_proxy));
    assert_eq!(empty.code, 200);
    assert_eq!(empty.body["effective"], json!({}));
    put(
        client,
        &site_proxy,
        json!({"host":"site.invalid","port":8100}),
    );
    let accounts = format!("{port}protocols/echolink/");
    assert!(
        client.get(&accounts).body["_links"]["item"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let account =
        edit(client, "POST", &accounts, json!({"configuration":{}})).headers["location"].clone();
    let proxy = format!("{account}proxy/");
    let proxy_view = effective(&proxy);
    let inherited = client.get(&proxy_view).body;
    assert_eq!(
        inherited["effective"],
        json!({"host":"site.invalid","port":8100})
    );
    for field in ["/host", "/port"] {
        assert_eq!(inherited["meta"]["sources"][field]["href"], site_proxy);
    }
    put(client, &proxy, json!({"host":"port.invalid"}));
    let mixed = client.get(&proxy_view).body;
    assert_eq!(
        mixed["effective"],
        json!({"host":"port.invalid","port":8100})
    );
    assert_eq!(mixed["meta"]["sources"]["/host"]["href"], proxy);
    assert_eq!(mixed["meta"]["sources"]["/port"]["href"], site_proxy);
    assert_eq!(
        client.get(&proxy).body["configuration"],
        json!({"host":"port.invalid"})
    );
    let view = effective(&account);
    assert_eq!(
        client.get(&view).body["_links"]["rpt:messages"][0]["href"],
        msg
    );
    let local = edit(
        client,
        "POST",
        &format!("{port}telemetry/messages/"),
        json!({"key":"hal-status","configuration":{"content":"LOCAL"}}),
    )
    .headers["location"]
        .clone();
    assert_eq!(
        client.get(&view).body["_links"]["rpt:messages"][0]["href"],
        local
    );
    assert_eq!(
        client.get(&effective(&defaults)).body["_links"]["rpt:messages"][0]["href"],
        msg
    );
    put(
        client,
        &account,
        json!({"status_message":"{ hal-status }","enabled":false}),
    );
    assert_eq!(
        client.get(&view).body["_links"]["rpt:messages"][0]["href"],
        local
    );
    let tag = client.etag(DESIRED);
    let count = rt.adoptions.load(Ordering::Acquire);
    for (method, path, body) in [
        ("DELETE", &msg, None),
        (
            "PUT",
            &local,
            Some(json!({"configuration":{"tone":{"sequence":"440/20"}}})),
        ),
        (
            "PATCH",
            &account,
            Some(
                json!([{"op":"add","path":"/configuration/status_message","value":"{ missing-hal-message }"}]),
            ),
        ),
    ] {
        let rejected = client.edit(method, path, body.as_ref());
        assert_eq!(rejected.code, 409, "{method} {path} {}", rejected.body);
        assert_eq!(client.etag(DESIRED), tag);
        assert_eq!(rt.adoptions.load(Ordering::Acquire), count);
    }
}

fn audio(client: &Client<'_>) {
    let port = port(client);
    let site = format!("{SITE_PATH}rx/audio/");
    let local = format!("{port}rx/audio/");
    put(
        client,
        &site,
        json!({"processing":{"compressor":{"defaults":{"ratio":3,"timing":{"attack_ms":25}}},"multiband_limiter":{"defaults":{"ratio":4}}}}),
    );
    put(
        client,
        &local,
        json!({"processing":{"compressor":{"mid":{"ratio":3},"high":{"ratio":5,"timing":{"attack_ms":27}}}}}),
    );
    let doc = client.get(&effective(&local)).body;
    for (path, value, href) in [
        ("/processing/compressor/low/ratio", 3.0, &site),
        ("/processing/compressor/mid/ratio", 3.0, &local),
        ("/processing/compressor/high/ratio", 5.0, &local),
        ("/processing/compressor/low/timing/attack_ms", 25.0, &site),
        ("/processing/compressor/high/timing/attack_ms", 27.0, &local),
        ("/processing/multiband_limiter/mid/ratio", 4.0, &site),
    ] {
        assert_eq!(
            doc["effective"].pointer(path).and_then(Value::as_f64),
            Some(value)
        );
        assert_eq!(doc["meta"]["sources"][path]["href"], *href, "{path}");
        assert_eq!(client.get(href).code, 200);
    }
}

fn validate_document(schema: &Value, document: &Value) {
    // The staged quality fixture supplies Debian's 2020-12 validator.
    if let Some(python) = std::env::var_os("RPTADV_HAL_SCHEMA_PYTHON") {
        let mut checker=Command::new(python).args(["-c",r#"
import json,sys
from decimal import Decimal
from jsonschema import Draft202012Validator
pair=json.load(sys.stdin,parse_float=Decimal)
schema=pair["schema"]
Draft202012Validator.check_schema(schema)
Draft202012Validator(schema,format_checker=Draft202012Validator.FORMAT_CHECKER).validate(pair["document"])
"#]).stdin(std::process::Stdio::piped()).spawn().unwrap();
        serde_json::to_writer(
            checker.stdin.take().unwrap(),
            &json!({"schema":schema,"document":document}),
        )
        .unwrap();
        assert!(
            checker.wait().unwrap().success(),
            "served schema rejected document"
        );
    }
}
fn checked_schema(client: &Client<'_>, template: &str, path: &str) -> (Value, Value) {
    let links = client.get("/api/v1/openapi.json").body;
    let href=links["paths"][template]["get"]["responses"]["200"]["content"]["application/hal+json"]["schema"]["$ref"].as_str().unwrap();
    let schema = client.get(href);
    let doc = client.get(path);
    assert_eq!(schema.code, 200);
    assert_eq!(doc.code, 200);
    validate_document(&schema.body, &doc.body);
    eprintln!("Validated complete authenticated response at {path} against {href}");
    (doc.body, schema.body)
}
fn equipment_devices(client: &Client<'_>) {
    use std::os::fd::AsRawFd;

    let port = port(client);
    let port_key = client.get(&port).body["key"].as_str().unwrap().to_owned();
    let collection = format!("{SITE_PATH}devices/");
    assert_eq!(
        client.get(SITE_PATH).body["_links"]["rpt:devices"]["href"],
        collection
    );
    assert_eq!(client.get(&format!("{port}devices/")).code, 404);
    let (collection_body, _) = checked_schema(client, "/configuration/site/devices/", &collection);
    assert!(collection_body["discovered"].is_array());
    let created = edit(
        client,
        "POST",
        &collection,
        json!({
            "key":"parallel:/dev/parport9",
            "configuration":{"type":"parallel","device":"/dev/parport9","base_address":956}
        }),
    );
    let path = &created.headers["location"];
    let (authored, _) = checked_schema(client, "/configuration/site/devices/{member}/", path);
    assert_eq!(authored["configuration"]["base_address"], 956);
    edit(
        client,
        "PATCH",
        path,
        json!([
            {"op":"replace","path":"/configuration/base_address","value":888}
        ]),
    );
    assert_eq!(client.get(path).body["configuration"]["base_address"], 888);
    let mut view = client.get("/api/v1/");
    for relation in ["rpt:effective", "rpt:site", "rpt:devices"] {
        view = client.get(view.body["_links"][relation]["href"].as_str().unwrap());
        assert_eq!(view.code, 200, "{relation}: {}", view.body);
    }
    assert!(view.body.get("discovered").is_none());
    let index = view.body["effective"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .position(|id| id == &authored["id"])
        .expect("authored parallel interface in the effective device collection");
    let member = view.body["_links"]["item"][index]["href"].as_str().unwrap();
    assert_eq!(member, effective(path));
    let device = client.get(member);
    assert_eq!(device.code, 200);
    assert_eq!(device.body["effective"]["base_address"], 888);
    assert_eq!(device.body["_links"]["rpt:source"]["href"], path.as_str());

    let output = json!({
        "key":"equipment-test",
        "configuration":{
            "enabled":false, "allow_ports":[port_key], "deny_ports":[],
            "source":{"type":"parallel","device":"/dev/parport9","pin":"4"}
        }
    });
    assert_eq!(
        client
            .edit("POST", &format!("{port}outputs/"), Some(&output))
            .code,
        405
    );
    let created = edit(client, "POST", &format!("{SITE_PATH}outputs/"), output);
    let (authored, _) = checked_schema(
        client,
        "/configuration/site/outputs/{member}/",
        &created.headers["location"],
    );
    assert_eq!(authored["configuration"]["source"]["pin"], "4");
    assert_eq!(authored["configuration"]["allow_ports"], json!([port_key]));
    assert!(client.edit("DELETE", path, None).code < 300);
    assert_eq!(client.get(path).code, 404);

    let serial = edit(
        client,
        "POST",
        &format!("{SITE_PATH}inputs/"),
        json!({"key":"serial-monitor","configuration":{"enabled":true,
            "source":{"type":"serial","device":"/dev/ttyUSB-rptadv-fixture","pin":"CTS"}}}),
    );
    let serial = &serial.headers["location"];
    put(
        client,
        &format!("{port}memories/"),
        json!({"entries":[{
            "frequency":146.52,"mode":"FM",
            "offset":{"enabled":false,"direction":"plus","frequency":0.6},
            "rx_ctcss":{"enabled":false,"frequency":100},
            "tx_ctcss":{"enabled":false,"frequency":100}
        }]}),
    );
    put(
        client,
        &format!("{port}radio/"),
        json!({"startup_memory":1}),
    );
    put(
        client,
        &format!("{port}limits/"),
        json!({"rx_ranges_mhz":[[144,148]],"modes":["FM"]}),
    );
    edit(
        client,
        "PATCH",
        &port,
        json!([{"op":"add","path":"/configuration/enabled","value":true}]),
    );
    let control = format!("{port}control/");
    let rig = |model: &str, device: Option<&str>| {
        let mut setting = json!({"enabled":true,"backend":"hamlib","hamlib":{"model":model}});
        if let Some(path) = device {
            setting["hamlib"]["device"] = json!(path);
        }
        setting
    };
    put(
        client,
        &control,
        rig("RIG_MODEL_NETRIGCTL", Some("127.0.0.1:4532")),
    );
    let current = client.get(&effective(&control)).body["effective"].clone();
    assert_eq!(current["enabled"], true);
    assert_eq!(current["hamlib"]["device"], "127.0.0.1:4532");
    let desired = client.etag(DESIRED);
    for device in [
        None,
        Some("/dev/ttyUSB-rptadv-missing"),
        Some("127.0.0.1:0"),
    ] {
        let fields = rig("RIG_MODEL_IC7300", device);
        let rejected = client.edit("PUT", &control, Some(&json!({"configuration":fields})));
        assert_eq!(rejected.code, 409, "{:?} {}", device, rejected.body);
        assert_eq!(client.etag(DESIRED), desired);
        assert_eq!(client.get(&effective(&control)).body["effective"], current);
    }
    // Hold a real serial endpoint separate from the site's monitored input.
    let master = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ptmx")
        .unwrap();
    let mut number = 0_u32;
    // SAFETY: master is a live PTY descriptor and TIOCGPTN writes one unsigned integer.
    let result = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGPTN, &raw mut number) };
    assert_eq!(result, 0);
    // SAFETY: master stays open while its slave path is selected.
    assert_eq!(unsafe { libc::unlockpt(master.as_raw_fd()) }, 0);
    let slave = format!("/dev/pts/{number}");
    put(client, &control, rig("RIG_MODEL_IC7300", Some(&slave)));
    for (path, field) in [
        (&control, "configuration"),
        (&effective(&control), "effective"),
    ] {
        let row = client.get(path);
        assert_eq!(row.code, 200);
        assert_eq!(row.body[field]["hamlib"]["device"], slave);
    }
    put(client, &control, rig("RIG_MODEL_DUMMY", None));
    let dummy = client.get(&effective(&control)).body;
    assert_eq!(dummy["effective"]["enabled"], true);
    assert_eq!(dummy["effective"]["hamlib"]["model"], "RIG_MODEL_DUMMY");
    assert_eq!(
        client.get(&effective(serial)).body["effective"]["source"]["pin"],
        "CTS"
    );

    let tx_config = format!("{port}tx/signaling/");
    // The simplex preset selects no PTT actuator. Let the rig supply its own default.
    edit(
        client,
        "PATCH",
        &tx_config,
        json!([{"op":"remove","path":"/configuration/ptt/source"}]),
    );
    put(
        client,
        &control,
        json!({"enabled":true,"backend":"parallel","parallel":{"model":"rtx","device":"/dev/parport3"}}),
    );
    let tx = effective(&tx_config);
    let interface = effective(&format!("{port}interface/"));
    let site_interface = format!("{SITE_PATH}interface/");
    let ptt_sources = || {
        let (signal, _) = checked_schema(client, "/effective/ports/{port}/tx/signaling/", &tx);
        let (connector, _) =
            checked_schema(client, "/effective/ports/{port}/interface/", &interface);
        assert_eq!(signal["effective"]["ptt"]["source"], "parallel");
        assert_eq!(signal["effective"]["ptt"]["pin"], json!([5]));
        assert_eq!(connector["effective"]["parallel"]["outputs"]["5"], "ptt");
        (
            signal["meta"]["sources"]["/ptt/pin"].clone(),
            connector["meta"]["sources"]["/parallel/outputs/5"].clone(),
        )
    };
    let built_in = json!({"kind":"built-in"});
    assert_eq!(ptt_sources(), (built_in.clone(), built_in));

    put(
        client,
        &site_interface,
        json!({"parallel":{"outputs":{"5":"ptt"}}}),
    );
    assert_eq!(
        ptt_sources(),
        (
            json!({"kind":"derived","sources":[{"href":site_interface}]}),
            json!({"kind":"resource","href":site_interface}),
        )
    );
}

pub(super) fn mailbox_plaintext_pin(client: &Client<'_>, fixture: &Fixture) {
    use rpt_advanced_core::config::{
        resources::profiles::credentials::CredentialSlot, verify_mailbox_pin,
    };
    const INITIAL: &str = "053247";
    const CHANGED: &str = "067824";
    let mailboxes = format!("{SITE_PATH}mailboxes/");
    let create = client.edit(
        "POST",
        &mailboxes,
        Some(&json!({"key":"749","configuration":{
            "first_name":"Test","callsign":"N0TEST","pin":INITIAL
        }})),
    );
    assert_eq!(create.code, 201);
    let mailbox = &create.headers["location"];
    let id = mailbox
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let redact = |body: &Value| {
        let text = body.to_string();
        assert!(body.pointer("/configuration/pin").is_none());
        assert!(body.pointer("/configuration/pin_hash").is_none());
        assert!(!text.contains(INITIAL) && !text.contains(CHANGED) && !text.contains("$argon2id$"));
    };
    let credential = |valid: &str, invalid: &str| {
        let store = WorkingFiles::open(&fixture.0).unwrap();
        let guard = store.try_edit().unwrap();
        let selected = Transaction::new(&guard, LIMITS).inspect().unwrap();
        let retained = selected
            .private
            .credentials()
            .unwrap()
            .retain(id, CredentialSlot::Pin)
            .unwrap();
        let hash = std::str::from_utf8(retained.bytes.expose_bytes()).unwrap();
        assert!(verify_mailbox_pin(hash, valid));
        assert!(!verify_mailbox_pin(hash, invalid));
        retained.version()
    };
    redact(&create.body);
    client.ready();
    let initial_version = credential(INITIAL, CHANGED);
    let saved = client.get(mailbox);
    redact(&saved.body);
    assert_eq!(saved.body["meta"]["credentials"]["pin_configured"], true);
    assert_eq!(
        saved.body["configuration"],
        json!({"first_name":"Test","callsign":"N0TEST"})
    );

    let preserved = client.edit(
        "PUT",
        mailbox,
        Some(&json!({"configuration":{
            "first_name":"Other","callsign":"N0TEST"
        }})),
    );
    assert_eq!(preserved.code, 202);
    redact(&preserved.body);
    client.ready();
    assert!(credential(INITIAL, CHANGED) == initial_version);
    assert_eq!(
        client.get(mailbox).body["configuration"]["first_name"],
        "Other"
    );

    for patch in [
        json!([{"op":"replace","path":"/configuration/pin","value":"12x4"}]),
        json!([{"op":"replace","path":"/configuration/pin","value":1234}]),
        json!([{"op":"test","path":"/configuration/pin","value":INITIAL}]),
        json!([{"op":"copy","from":"/configuration/pin_hash","path":"/configuration/first_name"}]),
        json!([{"op":"replace","path":"/configuration/pin","value":CHANGED},
            {"op":"replace","path":"/configuration/pin_hash","value":"fixture"}]),
    ] {
        let rejected = client.edit("PATCH", mailbox, Some(&patch));
        assert_eq!(rejected.code, 422);
        redact(&rejected.body);
    }
    assert!(credential(INITIAL, CHANGED) == initial_version);

    let changed = client.edit(
        "PATCH",
        mailbox,
        Some(&json!([
            {"op":"replace","path":"/configuration/pin","value":CHANGED}
        ])),
    );
    assert_eq!(changed.code, 202);
    redact(&changed.body);
    client.ready();
    assert!(credential(CHANGED, INITIAL) != initial_version);
    redact(&client.get(mailbox).body);
    assert_eq!(client.edit("DELETE", mailbox, None).code, 202);
    client.ready();
}

fn command_message_dependencies(client: &Client<'_>) {
    let port = port(client);
    let message = |owner: &str, content: &str| {
        edit(
            client,
            "POST",
            &format!("{owner}telemetry/messages/"),
            json!({"key":"station-notice","configuration":{"content":content}}),
        )
        .headers["location"]
            .clone()
    };
    let site_message = message(SITE_PATH, "Site notice");
    let commands = format!("{port}command/settings/");
    put(
        client,
        &commands,
        json!({"mappings":{"station_notice":{
            "command":"A","protected":false,"action":"message",
            "message":"{ station-notice }","destination":"local"
        }}}),
    );
    let say = json!({"action":"message","destination":"local","message":"{ station-notice }"});
    let pause = json!({"action":"pause","timing":{"duration_ms":200}});
    let actions = json!([say, pause, say]);
    let macro_path = edit(
        client,
        "POST",
        &format!("{port}command/macros/"),
        json!({"key":"report_station","configuration":{"actions":actions}}),
    )
    .headers["location"]
        .clone();
    let check = |source: &str| {
        let mapping = client.get(&effective(&commands));
        assert_eq!(mapping.code, 200);
        assert_eq!(
            mapping.body["effective"]["mappings"]["station_notice"]["message"],
            "{ station-notice }"
        );
        assert_eq!(
            mapping.body["_links"]["rpt:messages"],
            json!([{"href":source}])
        );
        for (href, fields) in [
            (&macro_path, "configuration"),
            (&effective(&macro_path), "effective"),
        ] {
            let reply = client.get(href);
            assert_eq!(reply.code, 200);
            assert_eq!(reply.body[fields]["actions"], actions);
            assert_eq!(
                reply.body["_links"]["rpt:messages"],
                json!([{"href":source}])
            );
        }
    };
    check(&site_message);
    let local_message = message(&port, "Port notice");
    assert_ne!(site_message, local_message);
    check(&local_message);

    // A current resource ETag cannot make an obsolete field-level edit valid.
    let revision = client.etag(DESIRED);
    let tag = client.etag(&macro_path);
    let stale = json!([
        {"op":"test","path":"/configuration/actions","value":[say]},
        {"op":"replace","path":"/configuration/actions","value":[pause]}
    ]);
    assert_eq!(
        client
            .send("PATCH", &macro_path, Some(("If-Match", &tag)), Some(&stale))
            .code,
        409
    );
    assert_eq!(client.etag(DESIRED), revision);
    assert_eq!(client.etag(&macro_path), tag);
    check(&local_message);

    assert_eq!(client.edit("DELETE", &local_message, None).code, 202);
    client.ready();
    assert_eq!(client.get(&local_message).code, 404);
    check(&site_message);
}

fn message_sound_upload(client: &Client<'_>, runtime: &RuntimeFixture) {
    runtime
        .validate_message_uploads
        .store(true, Ordering::Release);
    let text = "UklGRoQAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YWAAAAAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADA=";
    for family in [
        "messages",
        "announcements",
        "identifiers",
        "tails",
        "courtesies",
    ] {
        let mut fields =
            json!({"name":"Station clip", "file_contents":text, "morse":{"text":"CLIP"}});
        if family == "courtesies" {
            fields["input"] = "webrtc".into();
        }
        let created = edit(
            client,
            "POST",
            &format!("{SITE_PATH}telemetry/{family}/"),
            json!({"key":"sample-clip","configuration":fields}),
        );
        let path = &created.headers["location"];
        let template = format!("site/telemetry/{family}/{{member}}/");
        let (authored, _) = checked_schema(client, &format!("/configuration/{template}"), path);
        let (projected, _) =
            checked_schema(client, &format!("/effective/{template}"), &effective(path));
        assert_eq!(authored["configuration"]["file_contents"], text);
        assert_eq!(projected["effective"]["file_contents"], text);
        assert_eq!(authored["key"], "sample-clip");
        assert_eq!(authored["configuration"]["name"], "Station clip");
        let toggle = !matches!(family, "messages" | "courtesies");
        let mut patch =
            json!([{"op":"replace","path":"/configuration/name","value":"Renamed clip"}]);
        if toggle {
            assert_eq!(projected["effective"]["enabled"], true);
            patch
                .as_array_mut()
                .unwrap()
                .push(json!({"op":"add","path":"/configuration/enabled","value":false}));
        }
        edit(client, "PATCH", path, patch);
        let renamed = client.get(path).body;
        assert_eq!(renamed["id"], authored["id"]);
        assert_eq!(renamed["key"], "sample-clip");
        assert_eq!(renamed["configuration"]["name"], "Renamed clip");
        if toggle {
            assert_eq!(
                client.get(&effective(path)).body["effective"]["enabled"],
                false
            );
        }
        let corrupt = json!([{"op":"replace","path":"/configuration/file_contents","value":"ZkxhQ2ludmFsaWQgYXVkaW8="}]);
        assert_eq!(client.edit("PATCH", path, Some(&corrupt)).code, 422);
        assert_eq!(
            client.get(path).body["configuration"]["file_contents"],
            text
        );
    }
}

struct RemoveVoiceRoot(std::path::PathBuf);
impl Drop for RemoveVoiceRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn recorded_announcement_retention(scenario: &mut Scenario<'_>) {
    let store = scenario.fixture.managed_store().unwrap();
    let root = store.voice_root();
    let _cleanup = RemoveVoiceRoot(root.clone());
    let _voice = crate::voice_storage::VoiceStore::open(root.clone(), Default::default()).unwrap();
    let managed = root.join("announcement-79519814-cc32-41c7-93f7-8326ba426edd.opus");
    let voicemail = root.join("a7804da2-2133-477a-be82-750eefcdf32d.opus");
    let custom = root.join("announcement-custom.opus");
    let symlink = root.join("announcement-c52883bd-66ed-47e3-ae53-e3c2f9ad06bf.opus");
    let alias = root.join("shared-recording.opus");
    fs::write(&managed, b"managed recording fixture").unwrap();
    fs::write(&voicemail, b"voicemail fixture").unwrap();
    fs::write(&custom, b"custom audio fixture").unwrap();
    std::os::unix::fs::symlink(&custom, &symlink).unwrap();
    std::os::unix::fs::symlink(&managed, &alias).unwrap();
    scenario.serve_with_store(store, inputs(), |client, runtime| {
        let create = |key, file: &std::path::Path| {
            edit(
                client,
                "POST",
                "/api/v1/configuration/site/telemetry/announcements/",
                json!({"key":key,"configuration":{"file":file}}),
            )
            .headers["location"]
                .clone()
        };
        let announcement = create("alias-clip", &alias);
        client.ready();
        let shared = create("shared-clip", &managed);
        client.ready();
        assert_eq!(client.edit("DELETE", &shared, None).code, 202);
        client.ready();
        assert_eq!(client.get(&shared).code, 404);
        assert!(
            managed.is_file(),
            "the announcement still uses the shared recording"
        );

        runtime.rollback.store(true, Ordering::Release);
        assert_eq!(client.edit("DELETE", &announcement, None).code, 202);
        let limit = Instant::now() + Duration::from_secs(5);
        while client.get("/api/v1/health/").body["status"]["historical_activation"] != "failed" {
            assert!(Instant::now() < limit, "expected confirmed rollback");
            thread::sleep(Duration::from_millis(4));
        }
        assert!(
            managed.is_file(),
            "last-known-good still uses the recording"
        );
        assert_eq!(
            recover(client, "restore_configuration", "last_known_good").body["receipt"]["state"],
            "completed"
        );
        client.ready();
        assert_eq!(client.edit("DELETE", &announcement, None).code, 202);
        client.ready();
        let limit = Instant::now() + Duration::from_secs(1);
        while managed.exists() {
            assert!(
                Instant::now() < limit,
                "unreferenced announcement remained on disk"
            );
            thread::sleep(Duration::from_millis(4));
        }
        for untouched in [&voicemail, &custom, &symlink] {
            assert!(untouched.exists());
        }
    });

    let pinned = root.join("announcement-9f27cf5e-9236-4843-a892-4beb6531157b.opus");
    fs::write(&pinned, b"recording fixture selected by retained recovery").unwrap();
    let announcement = scenario.serve(inputs(), |client, _| {
        let created = edit(
            client,
            "POST",
            &format!("{SITE_PATH}telemetry/announcements/"),
            json!({"key":"retained-clip","configuration":{"file":pinned}}),
        );
        client.ready();
        created.headers["location"].clone()
    });
    let mut state = StatePointer::decode(&fs::read(scenario.fixture.0.join("state.json")).unwrap())
        .unwrap()
        .value;
    state.retained_recovery.push(state.desired.clone());
    scenario.fixture.put("state.json", &state.encode().unwrap());
    let apply = |client: &Client<'_>| {
        let receipt = operation(
            client,
            json!({
                "submitted":true, "action":{"action":"apply_configuration"},
                "desired_etag":client.etag(DESIRED)
            }),
        );
        assert_eq!(receipt.code, 200, "{}", receipt.body);
        assert_eq!(receipt.body["receipt"]["state"], "completed");
    };
    scenario.serve(inputs(), |client, _| {
        fs::write(&managed, b"unreferenced recording").unwrap();
        apply(client);
        assert!(pinned.is_file());
        assert!(!managed.exists());
        assert_eq!(client.edit("DELETE", &announcement, None).code, 202);
        client.ready();
        assert_eq!(client.get(&announcement).code, 404);
    });
    assert!(
        pinned.is_file(),
        "retained recovery still uses the recording"
    );

    let retained = scenario
        .fixture
        .0
        .join("manifests")
        .join(format!("{}.json", state.desired.manifest.as_str()));
    let held = scenario.fixture.0.join("test-held-recording-manifest");
    scenario.serve(inputs(), |client, runtime| {
        fs::write(&managed, b"unreferenced recording").unwrap();
        fs::rename(&retained, &held).unwrap();
        apply(client);
        fs::rename(&held, &retained).unwrap();
        assert!(
            runtime
                .recording_cleanup_warning
                .swap(false, Ordering::AcqRel)
        );
        assert!(pinned.is_file() && managed.is_file());

        apply(client);
        assert!(!runtime.recording_cleanup_warning.load(Ordering::Acquire));
        assert!(pinned.is_file());
        assert!(!managed.exists());
    });
}

fn speech_voices(client: &Client<'_>, runtime: &RuntimeFixture, store_root: &Path) {
    let root = client.get("/api/v1/").body;
    let catalogue = root["_links"]["rpt:speech-voices"]["href"]
        .as_str()
        .unwrap();
    let api = client.get("/api/v1/openapi.json").body;
    let post = &api["paths"]["/speech/voices/"]["post"];
    assert!(
        !post["parameters"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|header| {
                header["name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case("if-match"))
                    && header["required"] == true
            })
    );
    assert!(post["responses"]["201"]["headers"].get("ETag").is_some());
    assert!(
        post["requestBody"]["content"]
            .get("application/hal+json")
            .is_some()
    );
    let initial = client.get(catalogue);
    assert_eq!(initial.body["upload_supported"], true);
    let app = |name: &str| json!({"configuration":{"name":name,"bytes":6,"model_config":{"audio":{"sample_rate":16000}}}});
    for (body, status) in [
        (app(""), 422),
        (
            json!({"configuration":{"name":"Too large","bytes":268435457,"model_config":{"audio":{"sample_rate":16000}}}}),
            413,
        ),
        (
            json!({"configuration":{"name":"Bad rate","bytes":6,"model_config":{"audio":{"sample_rate":7999}}}}),
            422,
        ),
    ] {
        assert_eq!(
            client.send("POST", catalogue, None, Some(&body)).code,
            status
        );
    }
    let start = client.send("POST", catalogue, None, Some(&app("Example Sherpa voice")));
    assert_eq!(start.code, 201);
    let member = &start.headers["location"];
    let initial_tag = &start.headers["etag"];
    assert_eq!(start.body["ready"], false);
    let chunk = |offset, data: &str| json!([{"op":"test","path":"/offset","value":offset},{"op":"add","path":"/chunk","value":data}]);
    let mut wrong_path = chunk(0, "YWJj");
    wrong_path[1]["path"] = json!("/model");
    for invalid in [json!([]), wrong_path, chunk(0, "not-base64")] {
        assert_eq!(client.edit("PATCH", member, Some(&invalid)).code, 422);
    }
    // The last unpadded quartet at the encoded size limit decodes one byte
    // beyond the chunk cap. Check both limits over the ordinary HAL endpoint.
    let encoded_limit = (512 * 1024_usize).div_ceil(3) * 4;
    for size in [encoded_limit, encoded_limit + 4] {
        let oversized = "A".repeat(size);
        assert_eq!(
            client
                .edit("PATCH", member, Some(&chunk(0, &oversized)))
                .code,
            413
        );
    }
    assert_eq!(
        client.edit("PATCH", member, Some(&chunk(1, "YWJj"))).code,
        412
    );
    assert_eq!(client.get(member).body["offset"], 0);
    let first = client.send(
        "PATCH",
        member,
        Some(("If-Match", initial_tag)),
        Some(&chunk(0, "YWJj")),
    );
    assert_eq!(first.code, 200);
    assert_eq!(first.body["offset"], 3);
    assert_eq!(first.body["ready"], false);
    assert_eq!(
        client
            .send(
                "PATCH",
                member,
                Some(("If-Match", initial_tag)),
                Some(&chunk(0, "YWJj"))
            )
            .code,
        412
    );
    let last = client.edit(
        "PUT",
        member,
        Some(&json!({"configuration":{"offset":3,"chunk":"ZGVm"}})),
    );
    assert_eq!(last.code, 200);
    assert_eq!(last.body["ready"], true);
    assert_eq!(last.body["provider"], "sherpa");
    assert_eq!(last.body["offset"], 6);
    assert_eq!(last.body["sample_rate_hz"], 16000);
    assert_eq!(
        client.edit("PATCH", member, Some(&chunk(6, "YWJj"))).code,
        409
    );
    let model = last.body["model"].as_str().unwrap();
    assert_eq!(fs::read(model).unwrap(), b"abcdef");
    checked_schema(client, "/speech/voices/", catalogue);
    checked_schema(client, "/speech/voices/{request}/", member);
    assert!(
        client.get(catalogue).body["_embedded"]["item"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == last.body["id"] && item["ready"] == true)
    );

    let rejected = client.send("POST", catalogue, None, Some(&app("Invalid fixture model")));
    assert_eq!(rejected.code, 201);
    let rejected_path = &rejected.headers["location"];
    let result = client.edit("PATCH", rejected_path, Some(&chunk(0, "ZmFpbGVk")));
    assert_eq!(result.code, 422);
    let draft = client.get(rejected_path).body;
    assert_eq!(draft["offset"], 6);
    assert_eq!(draft["ready"], false);
    assert!(!Path::new(draft["model"].as_str().unwrap()).exists());
    assert_eq!(client.edit("DELETE", rejected_path, None).code, 204);

    let general = format!("{SITE_PATH}telemetry/settings/");
    put(
        client,
        &general,
        json!({"speech":{"voice":model,"timing":{"speed_percent":90}}}),
    );
    assert_eq!(
        client.get(&general).body["configuration"]["speech"]["timing"],
        json!({"speed":"medium"})
    );
    let spare = client.send("POST", catalogue, None, Some(&app("Spare Sherpa voice")));
    assert_eq!(spare.code, 201);
    let spare = &spare.headers["location"];
    let uploaded = client.edit("PATCH", spare, Some(&chunk(0, "YWJjZGVm")));
    assert_eq!(uploaded.code, 200);
    assert_eq!(uploaded.body["ready"], true);
    assert_eq!(client.edit("DELETE", spare, None).code, 204);
    assert_eq!(client.get(spare).code, 404);
    assert_eq!(client.get(member).body["ready"], true);
    assert_eq!(
        client.get(&general).body["configuration"]["speech"]["voice"],
        model
    );
    let speed =
        json!([{"op":"replace","path":"/configuration/speech/timing/speed","value":"slow"}]);
    edit(client, "PATCH", &general, speed);
    assert_eq!(
        client.get(&effective(&general)).body["effective"]["speech"]["timing"],
        json!({"speed":"slow"})
    );
    assert_eq!(client.edit("DELETE", member, None).code, 409);
    put(client, &general, json!({}));
    let alias = store_root.join("voice-model-alias.sherpa.onnx");
    std::os::unix::fs::symlink(model, &alias).unwrap();
    let port = port(client);
    let part = edit(
        client,
        "POST",
        &format!("{port}telemetry/messages/"),
        json!({
            "key":"model-use","configuration":{"speech":{"model":alias},"morse":{"text":"TEST"}}
        }),
    )
    .headers["location"]
        .clone();
    assert_eq!(
        client.get(&part).body["configuration"]["speech"]["model"],
        alias.to_str().unwrap()
    );
    assert_eq!(client.edit("DELETE", member, None).code, 409);

    let prior = client.get(DESIRED).body["desired_revision"].clone();
    runtime.rollback.store(true, Ordering::Release);
    assert_eq!(client.edit("DELETE", &part, None).code, 202);
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        let status = client.get("/api/v1/health/").body;
        if status["status"]["historical_activation"] == "failed" {
            break;
        }
        assert!(
            Instant::now() < until,
            "replacement did not roll back: {status}"
        );
        thread::sleep(Duration::from_millis(4));
    }
    assert_ne!(client.get(DESIRED).body["desired_revision"], prior);
    assert_eq!(client.get(&part).code, 404);
    assert_eq!(
        client.get("/api/v1/status/last-known-good/").body["last_known_good"],
        prior
    );
    assert_eq!(client.edit("DELETE", member, None).code, 409);
    assert_eq!(client.get(member).body["ready"], true);
    assert_eq!(fs::read(model).unwrap(), b"abcdef");

    let applied = operation(
        client,
        json!({"submitted":true,"action":{"action":"apply_configuration"},"desired_etag":client.etag(DESIRED)}),
    );
    assert_eq!(applied.code, 200, "{}", applied.body);
    assert_eq!(applied.body["receipt"]["state"], "completed");
    client.ready();
    assert_eq!(client.edit("DELETE", member, None).code, 204);
    assert_eq!(client.get(member).code, 404);
}

fn event_timezones(client: &Client<'_>, runtime: &RuntimeFixture) {
    let port = port(client);
    let closing = edit(
        client,
        "POST",
        &format!("{SITE_PATH}command/macros/"),
        json!({"key":"closing","configuration":{"actions":[{"action":"pause"}]}}),
    );
    let notice = edit(
        client,
        "POST",
        &format!("{port}command/macros/"),
        json!({"key":"notice","configuration":{"actions":[{"action":"pause"}]}}),
    );
    for (scope, key, peer) in [(SITE_PATH, "first", "4000"), (&port, "second", "4001")] {
        edit(
            client,
            "POST",
            &format!("{scope}permanent-groups/"),
            json!({"key":key,"configuration":{"remote_node":[peer]}}),
        );
    }
    let create = |fields: Value| {
        edit(client, "POST", &format!("{port}schedule/events/"), fields).headers["location"].clone()
    };
    let calendar = create(json!({
        "key":"calendar",
        "name":"Calendar display name",
        "sequence_number":2,
        "replace_permanent":"first",
        "start":{"at":"every day at 19:00 in America/Chicago","macro":"notice",
            "warnings":[{"at":"every day at 18:55 in Europe/London","macro":"notice"}]},
        "end":{"at":"every day at 20:00 in America/New_York","macro":"closing"}
    }));
    let (doc, schema) = checked_schema(
        client,
        "/effective/ports/{port}/schedule/events/{member}/",
        &effective(&calendar),
    );
    assert_eq!(
        doc["meta"]["timezones"],
        json!({
            "/start/at":"America/Chicago",
            "/start/warnings/0/at":"Europe/London",
            "/end/at":"America/New_York"
        })
    );
    assert_eq!(doc["sequence_number"], 2);
    assert_eq!(
        doc["_links"]["rpt:start-macro"]["href"],
        notice.headers["location"]
    );
    assert_eq!(
        doc["_links"]["rpt:warning-macro"][0]["href"],
        notice.headers["location"]
    );
    assert_eq!(
        doc["_links"]["rpt:end-macro"]["href"],
        closing.headers["location"]
    );
    assert_eq!(doc["meta"]["sources"]["/start/warnings"]["href"], calendar);
    assert_eq!(
        schema["properties"]["meta"]["properties"]["timezones"]["readOnly"],
        true
    );
    let authored = client.get(&calendar).body;
    let event = authored["id"].as_str().unwrap().parse().unwrap();
    let station = port.trim_end_matches('/').rsplit('/').next().unwrap();
    let owner = ResourceScope::Port(station.parse().unwrap());
    {
        let mut observed = runtime.observed.lock().unwrap();
        observed.status_ready = true;
        observed.domain = Arc::new(crate::management::live::Domain {
            resources: BTreeMap::from([((owner, event), json!({"issue":"provider"}))]),
            ..Default::default()
        });
    }
    let event = event.to_string();
    let events_status =
        format!("/api/v1/status/snapshot/?port={station}&topics=diagnostics,equipment");
    assert!(live_status::wait_for(client, &events_status, |body| {
        let status = &body["status"]["ports"][station];
        status["diagnostics"]["scheduled_events"][&event]["issue"] == "provider"
            && status["equipment"].get(&event).is_none()
    }));

    assert_eq!(authored["replace_permanent"], "first");
    assert_eq!(doc["replace_permanent"], json!(["first"]));
    assert_eq!(doc["name"], "Calendar display name");
    let edits = json!([
        {"op":"replace","path":"/name","value":"Renamed event"},
        {"op":"replace","path":"/replace_permanent","value":["first","second"]}
    ]);
    assert_eq!(client.edit("PATCH", &calendar, Some(&edits)).code, 202);
    client.ready();
    let (renamed, _) = checked_schema(
        client,
        "/effective/ports/{port}/schedule/events/{member}/",
        &effective(&calendar),
    );
    assert_eq!(renamed["key"], "calendar");
    assert_eq!(renamed["name"], "Renamed event");
    assert_eq!(renamed["replace_permanent"], json!(["first", "second"]));
    assert!(authored["meta"].get("timezones").is_none());
    assert_eq!(
        authored["start"]["at"],
        "every day at 19:00 in America/Chicago"
    );

    let startup = create(json!({
        "key":"startup",
        "start":{"at":"controller_start","macro":"notice"}
    }));
    let doc = client.get(&effective(&startup));
    assert_eq!(doc.code, 200);
    assert!(doc.body["meta"].get("timezones").is_none());
}

fn audience_schemas(client: &Client<'_>, port: &str) {
    let create = |at: &str, family: &str, key: &str, configuration: Value| {
        edit(
            client,
            "POST",
            &format!("{at}telemetry/{family}/"),
            json!({"key":key,"configuration":configuration}),
        )
        .headers["location"]
            .clone()
    };
    let general = format!("{SITE_PATH}telemetry/settings/");
    put(
        client,
        &general,
        json!({"speech":{"voice":"voice.onnx","level_db":-11},
            "morse":{"level_db":-17,"timing":{"speed_wpm":31}}}),
    );
    let message = create(
        SITE_PATH,
        "messages",
        "notice",
        json!({"name":"Original notice","morse":{"text":"CQ"},"playback":{"destination":"peers"}}),
    );
    let renamed = json!([{"op":"replace","path":"/configuration/name","value":"Renamed notice"}]);
    assert_eq!(client.edit("PATCH", &message, Some(&renamed)).code, 202);
    client.ready();
    let (part, _) = checked_schema(
        client,
        "/effective/site/telemetry/messages/{member}/",
        &effective(&message),
    );
    assert_eq!(part["key"], "notice");
    assert_eq!(part["effective"]["name"], "Renamed notice");
    assert_eq!(part["effective"]["speech"]["model"], "voice.onnx");
    for (pointer, value, expected) in [
        (
            "/speech/level_db",
            &part["effective"]["speech"]["level_db"],
            -11,
        ),
        (
            "/morse/level_db",
            &part["effective"]["morse"]["level_db"],
            -17,
        ),
        (
            "/morse/timing/speed_wpm",
            &part["effective"]["morse"]["timing"]["speed_wpm"],
            31,
        ),
    ] {
        assert_eq!(*value, expected);
        assert_eq!(part["meta"]["sources"][pointer]["href"], general);
    }
    assert_eq!(part["meta"]["sources"]["/speech/model"]["href"], general);
    let inherited = create(
        SITE_PATH,
        "identifiers",
        "id",
        json!({"morse":{"text":"CQ"},"playback":{"destination":"local_and_links"}}),
    );
    let id = create(
        port,
        "identifiers",
        "id",
        json!({"playback":{"destination":"peers","repeat":false}}),
    );
    let tail = create(
        port,
        "tails",
        "tail",
        json!({"content":"{ notice }","playback":{"destination":"peers"}}),
    );
    for (resource, route, key, expected) in [
        (
            &message,
            "site/telemetry/messages/{member}/",
            Some("peers"),
            "peers",
        ),
        (
            &inherited,
            "site/telemetry/identifiers/{member}/",
            Some("local_and_links"),
            "local_and_links",
        ),
        (
            &id,
            "ports/{port}/telemetry/identifiers/{member}/",
            None,
            "local_and_links",
        ),
        (
            &tail,
            "ports/{port}/telemetry/tails/{member}/",
            None,
            "local",
        ),
    ] {
        let (author, _) = checked_schema(client, &format!("/configuration/{route}"), resource);
        assert_eq!(
            author
                .pointer("/configuration/playback/destination")
                .and_then(Value::as_str),
            key
        );
        let (current, _) =
            checked_schema(client, &format!("/effective/{route}"), &effective(resource));
        assert_eq!(current["effective"]["playback"]["destination"], expected);
    }
}
fn schemas(client: &Client<'_>) {
    let limits = format!("{SITE_PATH}limits/");
    let template = "/effective/site/limits/";
    let (empty, schema) = checked_schema(client, template, &effective(&limits));
    assert_eq!(empty["effective"]["modes"], json!([]));
    for key in ["modes", "rx_ranges_mhz"] {
        assert_eq!(
            schema["properties"]["effective"]["properties"][key]["minItems"]
                .as_u64()
                .unwrap_or(0),
            0,
            "{key} effective empty allowed"
        );
        assert_eq!(
            client.get("/api/v1/schemas/limits/").body["properties"]["configuration"]["properties"]
                [key]["minItems"],
            1
        );
    }
    put(
        client,
        &limits,
        json!({"modes":["FM"],"rx_ranges_mhz":[[144,148]]}),
    );
    let (configured, _) = checked_schema(client, template, &effective(&limits));
    assert_eq!(configured["effective"]["modes"], json!(["FM"]));
    assert_eq!(
        configured["effective"]["rx_ranges_mhz"][0][0].as_f64(),
        Some(144.0)
    );
    let port = port(client);
    audience_schemas(client, &port);
    let accounts = format!("{port}protocols/allstarlink/");
    let loc=edit(client,"POST",&accounts,json!({"configuration":{"node_number":1234,"iax":{"registration_url":""},"status_post":{"url":""}}})).headers["location"].clone();
    let feed = "\u{feff}[extnodes]\r\n; Café\r\n123=radio@127.0.0.1:4569/123,127.0.0.1\r\n";
    let account = &loc;
    let tag = client.etag(account);
    let upload = json!([{"op":"add","path":"/configuration/directory_file_contents","value":feed}]);
    assert_eq!(
        client
            .send("PATCH", account, Some(("If-Match", &tag)), Some(&upload))
            .code,
        202
    );
    client.ready();
    assert_eq!(
        client
            .send("PATCH", account, Some(("If-Match", &tag)), Some(&upload))
            .code,
        412
    );
    let invalid =
        json!([{"op":"replace","path":"/configuration/directory_file_contents","value":"\0"}]);
    assert_eq!(client.edit("PATCH", account, Some(&invalid)).code, 422);
    assert_eq!(
        client.get(account).body["configuration"]["directory_file_contents"],
        feed
    );
    assert_eq!(
        client.get(&effective(account)).body["effective"]["directory_file_contents"],
        feed
    );
    let template = "/effective/ports/{port}/protocols/allstarlink/{member}/";
    let (disabled, _) = checked_schema(client, template, &effective(&loc));
    for (parent, key) in [("iax", "registration_url"), ("status_post", "url")] {
        assert!(disabled["effective"][parent].get(key).is_none());
    }
    put(
        client,
        &loc,
        json!({"iax":{"registration_url":"https://node.example/iax"},"status_post":{"url":"https://node.example/status"}}),
    );
    let (enabled, _) = checked_schema(client, template, &effective(&loc));
    assert_eq!(
        enabled["effective"]["iax"]["registration_url"],
        "https://node.example/iax"
    );
    assert_eq!(
        enabled["effective"]["status_post"]["url"],
        "https://node.example/status"
    );
}
fn poll(client: &Client<'_>, fixture: &Fixture, rt: &RuntimeFixture) {
    let count = || crate::management::FULL_PREPARATIONS.load(Ordering::Relaxed);
    let before = count();
    let fingerprint = client.get(STORAGE).body["working_fingerprint"].clone();
    for path in [
        "/api/v1/health/",
        "/api/v1/status/",
        DESIRED,
        STORAGE,
        "/api/v1/changes/",
    ] {
        assert_eq!(client.get(path).code, 200);
    }
    let site = "/api/v1/status/site/";
    let radio = "/api/v1/status/site/radio/";
    let initial = client.get(site);
    let section = client.get(radio);
    assert_eq!(initial.code, 200);
    assert_eq!(section.code, 200);
    assert!(initial.body["status"].get("resources").is_none());
    assert!(section.body["status"].get("resources").is_none());

    let sample = crate::management::resources::ResourceSampler::default()
        .poll(1000, || None)
        .unwrap();
    let expected = serde_json::to_value(&sample).unwrap();
    rt.observed.lock().unwrap().domain = Arc::new(crate::management::live::Domain {
        site_resources: Some(Arc::new(sample)),
        ..Default::default()
    });
    let sampled = client.get(site);
    assert_eq!(sampled.code, 200);
    assert_eq!(sampled.body["status"]["resources"], expected);
    assert_ne!(sampled.headers["etag"], initial.headers["etag"]);
    let unchanged = client.get(radio);
    assert_eq!(unchanged.code, 200);
    assert!(unchanged.body["status"].get("resources").is_none());
    assert_eq!(unchanged.headers["etag"], section.headers["etag"]);
    assert_eq!(count(), before, "status reads rebuilt domain profiles");
    let file = "working/site/metadata.json";
    let original = fs::read(fixture.0.join(file)).unwrap();
    let mut changed: Value = serde_json::from_slice(&original).unwrap();
    changed["configuration"]["name"] = json!("external");
    fixture.put(file, &serde_json::to_vec(&changed).unwrap());
    assert_ne!(client.get(STORAGE).body["working_fingerprint"], fingerprint);
    assert_eq!(count(), before);
    fixture.put(file, &original);
    put(
        client,
        SITE_PATH,
        json!({"name":"new revision","inherit_from":null}),
    );
    assert!(count() > before);
    assert!(
        rt.prepared_domain.lock().unwrap().upgrade().is_some(),
        "published views must retain the exact prepared runtime domain"
    );
    let after = count();
    client.get("/api/v1/health/");
    assert_eq!(count(), after);
}

/// Cold start retains the selected generation or adopts the canonical radio interface in its place.
fn first_cold_start_after_backup(fixture: &Fixture, migrate: bool) {
    use crate::management::graph::{Graph, fresh};
    use rpt_advanced_core::config::resources::PortKey;

    let reader = WorkingFiles::open(&fixture.0).unwrap();
    let guard = reader.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let selected = tx.inspect().unwrap();
    let interface = migrate.then(|| {
        let mut graph = Graph::selected(&selected.desired);
        let port = graph
            .create(
                ResourceScope::Site(SITE.parse().unwrap()),
                ResourceKind::Metadata,
                Some(PortKey::new("legacy port")),
            )
            .unwrap();
        graph
            .replace(
                port,
                json!({"name":"Legacy port","inherit_from":"site","enabled":false})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
        let interface = graph
            .ensure_section(ResourceScope::Port(port.id), ResourceKind::Interface)
            .unwrap();
        graph
            .replace(
                interface,
                json!({"audio":{"backend":"sound_chip","device_identifier":"fixture radio"}})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
        let legacy = graph.manifest(fresh().unwrap()).unwrap();
        tx.commit(
            Admission::Save {
                state: selected.digest,
            },
            &tx.inventory().unwrap(),
            &legacy,
            &graph.changed(),
            fresh().unwrap(),
        )
        .unwrap();
        tx.reconcile().unwrap();
        tx.record_activation(&tx.inspect().unwrap(), Activation::Confirmed)
            .unwrap();
        interface.id
    });
    let before = tx.inspect().unwrap().state.desired;
    let store = fixture.managed_store().unwrap();
    drop(guard);
    let runtime = Arc::new(RuntimeFixture::default());
    let coordinator = Coordinator::for_service(
        store,
        KeyId::new("example").unwrap(),
        Arc::clone(&runtime),
        Arc::new(inputs()),
    )
    .unwrap();
    // Join the sole scheduled worker. This runtime fixture confirms adoption synchronously.
    drop(coordinator);
    assert_eq!(
        runtime.adoptions.load(Ordering::Acquire),
        1,
        "released backup edit guard prevented the first cold-start adoption"
    );
    let guard = reader.try_edit().unwrap();
    let after = Transaction::new(&guard, LIMITS).inspect().unwrap();
    assert_eq!(after.status, StartupStatus::Ready);
    assert_eq!(after.state.activation, Activation::Confirmed);
    assert_eq!(
        runtime.observed().active_revision.as_deref(),
        Some(after.state.desired.revision.as_str())
    );
    if let Some(interface) = interface {
        assert_ne!(after.state.desired, before);
        assert_eq!(
            after.state.last_known_good.as_ref(),
            Some(&after.state.desired)
        );
        let (_, envelope) = after
            .desired
            .verified_objects()
            .find(|(id, _)| *id == interface)
            .unwrap();
        let fields: Value = serde_json::from_slice(envelope).unwrap();
        assert_eq!(
            fields["configuration"]["audio"],
            json!({"backend":"radio_interface","device_identifier":"fixture radio"})
        );
    } else {
        assert_eq!(after.state.desired, before);
    }
    assert!(!fixture.0.join("operations.json").exists());
}

/// The public constructor has no cold-start worker to release a provisional lease.
fn public_pending_after_backup(scenario: &mut Scenario<'_>) {
    use crate::configuration_transaction::maintenance::execute_test_request as maintenance;

    let fixture = scenario.fixture;
    let root = &fixture.0;
    let owner = WorkingFiles::open(root).unwrap();
    let mut request = json!({"store_root":root,"store_uuid":STORE});
    request["expected_state_sha256"] =
        maintenance(1, &request, None).unwrap()["state_sha256"].clone();
    let pending = |point| {
        if point == Boundary::IntentBarrier {
            Err(TransactionError::StorageFault)
        } else {
            Ok(())
        }
    };
    assert!(maintenance(2, &request, Some(&pending)).is_err());
    let selector = fs::read(root.join("state.json")).unwrap();
    let backup = owner.try_edit().unwrap();
    assert_eq!(
        Transaction::new(&backup, LIMITS).ordinary_writer_admission(STORE.parse().unwrap()),
        Err(TransactionError::Conflict)
    );
    let store = fixture.managed_store().unwrap();
    drop(backup);
    scenario.serve_with_store(store, inputs(), |client, runtime| {
        let health = client.get("/api/v1/health/");
        assert_eq!(health.code, 200);
        assert_eq!(health.body["status"]["storage"], "storage_fault");
        assert!(health.body["status"]["active_revision"].is_null());
        assert_eq!(client.get("/api/v1/").code, 200);
        assert_eq!(client.get(SITE_PATH).code, 200);
        assert!(runtime.inhibits.load(Ordering::Acquire) > 0);
        let edit = client.edit(
            "PUT",
            SITE_PATH,
            Some(&json!({"configuration":{"name":"Blocked"}})),
        );
        assert!(matches!(edit.code, 409 | 503));
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), 0);
        assert_eq!(runtime.dispatched.load(Ordering::Acquire), 0);
        assert!(!root.join("operations.json").exists());
        assert_eq!(fs::read(root.join("state.json")).unwrap(), selector);

        let lease = owner
            .try_writer_lease()
            .expect("pending public coordinator retained its provisional writer lease");
        drop(lease);
        maintenance(2, &request, None).unwrap();
        assert_eq!(client.get(SITE_PATH).code, 200);
        assert!(runtime.observed().active_revision.is_none());
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), 0);
        assert!(!root.join("operations.json").exists());
    });

    // A busy initial public refresh can discard only a lease still awaiting admission.
    for admitted in [false, true] {
        let checked = admitted.then(|| fixture.managed_store().unwrap());
        let backup = owner.try_edit().unwrap();
        let store = checked.unwrap_or_else(|| fixture.managed_store().unwrap());
        let app = Coordinator::new(
            store,
            KeyId::new("example").unwrap(),
            "/api/v1",
            Arc::new(RuntimeFixture::default()),
        )
        .unwrap();
        let offline = owner.try_writer_lease();
        if admitted {
            assert!(matches!(offline, Err(CaptureError::Busy)));
        } else {
            assert!(offline.is_ok());
        }
        drop(app);
        drop(backup);
    }
}

pub(super) fn run(
    case: &str,
    fixture: &Fixture,
    listener: &Listener,
    inbox: &mut CoordinatorInbox,
    client: &Client<'_>,
) {
    let mut scenario = Scenario {
        fixture,
        listener,
        inbox,
        client,
    };
    match case {
        "restore" | "reload" => recovery(&mut scenario, case == "restore"),
        "echo" => scenario.serve(inputs(), echo),
        "audio" => scenario.serve(inputs(), |c, _| audio(c)),
        "equipment-devices" => scenario.serve(inputs(), |c, _| equipment_devices(c)),
        "equipment-inventory" => scenario.serve(inputs(), |c, _| equipment_inventory::read(c)),
        "account-profile" => account_profile::run(&mut scenario),
        "operation-contention" => operation_contention(&mut scenario),
        "full-operation-ledger" => full_operation_ledger(&mut scenario),
        "uncertain-draft-submission" => uncertain_draft_submission(&mut scenario),
        "host-reload-lost-confirmation" => host_reload_lost_confirmation(fixture),
        "shutdown-pending-save" => shutdown_pending_save(&mut scenario),
        "single-port-mode" => scenario.serve(inputs(), single_port_mode),
        "legacy-multiport-mode" => legacy_multiport_mode(&mut scenario),
        "schemas" => scenario.serve(inputs(), |c, _| schemas(c)),
        "speech-voices" => {
            let root = scenario.fixture.0.clone();
            scenario.serve(inputs(), |client, runtime| {
                speech_voices(client, runtime, &root)
            })
        }
        "event-timezones" => scenario.serve(inputs(), event_timezones),
        "command-message-dependencies" => {
            scenario.serve(inputs(), |client, _| command_message_dependencies(client))
        }
        "message-sound-upload" => scenario.serve(inputs(), message_sound_upload),
        "recorded-announcement-retention" => recorded_announcement_retention(&mut scenario),
        "mailbox-plaintext-pin" => {
            scenario.serve(inputs(), |c, _| mailbox_plaintext_pin(c, fixture))
        }
        "live-status" => scenario.serve(inputs(), live_status::read),
        "snapshot-paging" => scenario.serve(inputs(), live_status::paging),
        "maintenance-lease" => scenario.serve(inputs(), |client, _| maintenance::read(client)),
        "native-maintenance-session" => native::run(&mut scenario, case),
        "standalone-operator-dtmf" => native::operator_dtmf::run(&scenario),
        "poll" => scenario.serve(inputs(), |c, rt| poll(c, fixture, rt)),
        "asterisk-managed" | "asterisk-private-pending" => {
            native::asterisk(&scenario, case == "asterisk-private-pending")
        }
        "standalone-managed" | "standalone-private-pending" => {
            native::standalone(&scenario, case == "standalone-private-pending")
        }
        "standalone-managed-direct-echo" => native::managed_echo::activation(&scenario),
        "standalone-managed-webrtc-receive-only" | "standalone-managed-webrtc-transceive" => {
            native::webrtc::run(&scenario, case == "standalone-managed-webrtc-transceive");
        }
        "standalone-managed-asl-activation"
        | "standalone-managed-asl-originate"
        | "standalone-managed-asl-permanent" => native::managed_asl::activation(&scenario, case),
        "native-private-authorized"
        | "native-private-outgoing-publication-retry"
        | "native-private-auto-attach"
        | "native-private-registration-retirement"
        | "native-private-retained-vad"
        | "native-private-managed-iax"
        | "native-private-inband"
        | "native-private-mailbox-access" => native::positive_phone(&scenario),
        "standalone-managed-phone-dial"
        | "standalone-managed-phone-pending"
        | "standalone-managed-phone-hangup"
        | "standalone-managed-phone-idle-rtp"
        | "standalone-managed-phone-progress"
        | "standalone-managed-phone-progress-terminal"
        | "standalone-managed-phone-rtp-handover" => {
            native::managed_phone_dial::run(&scenario, case)
        }
        "standalone-managed-phone-incoming" => native::managed_phone_incoming::run(&scenario),
        "managed-backup-first" | "managed-migrate-radio-interface" => {
            first_cold_start_after_backup(fixture, case == "managed-migrate-radio-interface")
        }
        "public-pending-backup" => public_pending_after_backup(&mut scenario),
        "standalone-managed-phone-prompt-clock"
        | "standalone-managed-phone-login-timers"
        | "standalone-managed-phone-login-barge"
        | "standalone-managed-phone-mix-minus" => native::managed_phone_incoming::run(&scenario),
        "inspection-after-reconciliation" => native::inspection_after_reconciliation(&scenario),
        "managed-bootstrap" | "managed-maintenance" | "managed-offline-first" | "inspection-r1" => {
            native::bootstrap(&scenario)
        }
        "native-runtime"
        | "native-site-resume-uncertain"
        | "native-site-zero"
        | "native-site-views"
        | "native-site-fence"
        | "native-site-fault-reload"
        | "native-site-claim-release"
        | "native-site-output-override"
        | "native-site-alarm-zero"
        | "native-site-alarm-live"
        | "native-site-action-fault"
        | "native-site-ptt-silence"
        | "native-inspection-registered"
        | "native-cold"
        | "native-preview-orphan"
        | "native-preview-committed"
        | "native-reopen"
        | "native-two-live"
        | "native-confirm"
        | "native-confirm-failure"
        | "native-remove"
        | "native-disable"
        | "native-stop"
        | "native-bookkeeping"
        | "native-repair"
        | "native-new-fault"
        | "native-local" => native::run(&mut scenario, case),
        "station-keyboard" => scenario.serve(inputs(), |c, _| station::keyboard(c)),
        "station-serial" => scenario.serve(inputs(), |c, _| station::serial(c)),
        "station-invalid" => scenario.serve(inputs(), station::invalid),
        "station-sparse-keyboard" => scenario.serve(inputs(), station::sparse_keyboard),
        "station-invalid-serial" => scenario.serve(inputs(), station::invalid_serial),
        "station-source-fallback" => scenario.serve(inputs(), station::source_fallback),
        _ => panic!("invalid fixture case"),
    }
}

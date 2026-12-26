//! Actual store and mTLS regressions for mutable dependencies and typed response contracts.
use super::*;
mod account_profile;
mod commissioning;
mod equipment_inventory;
mod live_status;
mod maintenance;
#[cfg(target_os = "linux")]
mod managed_voice_promotion;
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

mod cases {
    use super::{CASE, TEST};
    use std::process::Command;

    // Separate disposable processes allow libtest to schedule review cases independently.
    macro_rules! isolated {
        ($($name:ident),+ $(,)?) => {
            $(
                #[test]
                fn $name() {
                    let case = stringify!($name).replace('_', "-");
                    let status = Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", TEST, "--nocapture"])
                        .env(CASE, &case)
                        .status()
                        .unwrap();
                    assert!(status.success(), "HAL review case failed: {case}");
                }
            )+
        };
    }

    #[cfg(target_os = "linux")]
    isolated!(managed_voice_promotion);

    isolated!(
        retired_restore,
        reload_preserves_late_working_macro,
        reload_preserves_late_activation_confirmation,
        adoption_receipt_waits_for_public_hand_edit,
        adoption_receipt_expires_during_public_hand_edit,
        reload,
        echo,
        audio,
        equipment_devices,
        account_profile,
        commissioning,
        mailbox_plaintext_pin,
        operation_contention,
        operation_generation_changes,
        full_operation_ledger,
        public_operation_drafts_preserve_receipts_at_storage_limits,
        macro_draft_preserves_its_public_receipt_across_boots,
        uncertain_draft_submission,
        host_reload_lost_confirmation,
        station_reload,
        station_recovery,
        shutdown_pending_save,
        single_port_mode,
        legacy_multiport_mode,
        legacy_multiport_reload_single,
        appliance_probe,
        schemas,
        sparse_protocol_defaults,
        ignored_public_mailbox_does_not_hide_usable_configuration,
        speech_voices,
        speech_voice_queue_shutdown,
        speech_voice_commit_shutdown,
        native_gap83_speech_voice_published_shutdown,
        event_timezones,
        command_message_dependencies,
        message_sound_upload,
        recorded_announcement_retention,
        live_status,
        snapshot_paging,
        snapshot_contention,
        snapshot_shutdown,
        snapshot_abandoned,
        snapshot_abandoned_after_projection,
        snapshot_shutdown_after_projection,
        store_writer_disconnected,
        maintenance_lease,
        poll,
        native_runtime,
        native_site_zero,
        native_site_views,
        native_site_fence,
        native_site_fault_reload,
        native_site_resume_uncertain,
        native_site_claim_release,
        native_site_output_override,
        native_site_alarm_zero,
        native_site_alarm_live,
        native_site_action_fault,
        native_site_ptt_silence,
        native_cold,
        native_reopen,
        native_preview_orphan,
        native_preview_committed,
        native_two_live,
        native_confirm,
        native_confirm_failure,
        native_remove,
        native_disable,
        native_stop,
        native_inspection_registered,
        inspection_after_reconciliation,
        native_bookkeeping,
        native_repair,
        native_new_fault,
        native_local,
        managed_external_api,
        managed_backup_first,
        managed_migrate_radio_interface,
        public_pending_backup,
        cold_start_requires_explicit_bookkeeping_repair,
        station_keyboard,
        station_serial,
        station_invalid,
        station_sparse_keyboard,
        station_invalid_serial,
        station_source_fallback,
    );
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
    listener: &'a ReviewListener,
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
        self.serve_with_coordinator(store, inputs, |client, runtime, _| run(client, runtime))
    }

    fn serve_with_coordinator<T>(
        &mut self,
        store: Arc<ManagedStore>,
        inputs: ProfileInputs,
        run: impl FnOnce(&Client<'_>, &RuntimeFixture, &Coordinator<RuntimeFixture>) -> T,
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
                    if !self.listener.poll(&app, self.inbox) {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            });
            let _stop = Stop(&stopping);
            run(self.client, &rt, &app)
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

fn first_edit(client: &Client<'_>, method: &str, path: &str, request: Value) -> Reply {
    let reply = after_startup(client, path, |validator| {
        client.send(method, path, Some(("If-Match", validator)), Some(&request))
    });
    let expected = if method == "POST" { 201 } else { 202 };
    assert_eq!(
        reply.code, expected,
        "first {method} {path}: {}",
        reply.body
    );
    client.ready();
    reply
}

/// The published active revision can precede release of the cold-start writer.
fn after_startup(client: &Client<'_>, path: &str, send: impl Fn(&str) -> Reply) -> Reply {
    let validator = client.etag(path);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let reply = send(&validator);
        if reply.code != 409 || reply.body["error"] != "conflict" || Instant::now() >= deadline {
            return reply;
        }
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
    let saved = client.get(&first);
    let tag = &saved.headers["etag"];
    let desired = client.etag(DESIRED);
    let rename = |name: &str| json!([{"op":"replace","path":"/configuration/name","value":name}]);
    let change_name = |name: &str| {
        client.send(
            "PATCH",
            &first,
            Some(("If-Match", tag)),
            Some(&rename(name)),
        )
    };
    let empty_name = change_name("");
    assert_eq!(empty_name.code, 422);
    assert_eq!(empty_name.body["error"], "invalid_resource");
    assert_eq!(client.etag(DESIRED), desired);
    let unchanged = client.get(&first);
    assert_eq!(unchanged.body, saved.body);
    assert_eq!(unchanged.headers["etag"], *tag);

    assert_eq!(change_name("North radio").code, 202);
    client.ready();
    let renamed = client.get(&first).body;
    assert_eq!(renamed["id"], first_id);
    assert_eq!(renamed["configuration"]["name"], "North radio");
    assert_eq!(
        client.get(&effective(&first)).body["effective"]["name"],
        "North radio"
    );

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

    let status_query = operation(
        client,
        json!({
            "action":{"action":"radio_maintenance","operation":"status"},
            "targets":saved_order,
            "expected_active_revision":runtime.observed().active_revision.unwrap()
        }),
    );
    assert_eq!(status_query.code, 200, "{}", status_query.body);
    let query_path = status_query.body["_links"]["self"]["href"]
        .as_str()
        .unwrap();
    let before = client.get(query_path);
    assert_eq!(before.body["receipt"]["state"], "draft");
    let submit = json!([{"op":"add","path":"/configuration/submitted","value":true}]);
    let rejected = client.edit("PATCH", query_path, Some(&submit));
    assert_eq!(rejected.code, 422, "{}", rejected.body);
    let after = client.get(query_path);
    assert_eq!(after.body, before.body);
    assert_eq!(after.headers["etag"], before.headers["etag"]);

    let select_one = json!([{"op":"replace","path":"/configuration/targets","value":[first_id]}]);
    let corrected = client.edit("PATCH", query_path, Some(&select_one));
    assert_eq!(corrected.code, 200, "{}", corrected.body);
    assert_eq!(corrected.body["receipt"]["state"], "draft");
    assert_eq!(
        corrected.body["configuration"]["targets"],
        json!([first_id])
    );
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

fn legacy_multiport_mode(scenario: &mut Scenario<'_>, reload_single: bool) {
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
            if reload_single && key == "radio two" {
                let audio = graph
                    .ensure_section(port.scope, ResourceKind::RxAudio)
                    .unwrap();
                graph
                    .replace(
                        audio,
                        json!({"input_gain_db":4, "unrecognized_gain":3})
                            .as_object()
                            .unwrap()
                            .clone(),
                    )
                    .unwrap();
            }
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

    let root = scenario.fixture.0.clone();
    let working = root.join("working/site/metadata.json");
    scenario.serve(inputs(), |client, runtime| {
        assert_eq!(
            client.get(SITE_PATH).body["configuration"]["multiport"],
            true
        );
        if reload_single {
            use rpt_advanced_core::config::resources::ResourceWarning;

            let audio_path = format!("{second}rx/audio/");
            let audio = client.get(&audio_path).body;
            let id: ResourceId = audio["id"].as_str().unwrap().parse().unwrap();
            assert_eq!(audio["configuration"]["input_gain_db"].as_f64(), Some(4.0));
            assert!(audio["configuration"].get("unrecognized_gain").is_none());
            runtime.resource_warnings.lock().unwrap().clear();
            let apply = operation(
                client,
                json!({
                    "submitted": true, "action": {"action": "apply_configuration"},
                    "desired_etag": client.etag(DESIRED)
                }),
            );
            assert_eq!(apply.code, 200, "{}", apply.body);
            assert_eq!(apply.body["receipt"]["state"], "completed");
            assert!(
                runtime
                    .resource_warnings
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|warning| {
                        warning.resource.id == id
                            && warning.warning == ResourceWarning::UnknownField
                    })
            );

            let port = client.get(&second).body["id"].as_str().unwrap().to_owned();
            let mut site: Value = serde_json::from_slice(&fs::read(&working).unwrap()).unwrap();
            site["configuration"]["multiport"] = json!(false);
            fs::write(&working, serde_json::to_vec(&site).unwrap()).unwrap();
            fs::rename(
                root.join("working/ports").join(port),
                root.join("retired-port"),
            )
            .unwrap();
            let receipt = reload_working(client);
            assert_eq!(receipt.code, 200, "{}", receipt.body);
            assert_eq!(receipt.body["receipt"]["state"], "completed");
            assert_eq!(client.get(&audio_path).code, 404);
        } else {
            assert_eq!(client.edit("DELETE", &second, None).code, 202);
        }
        client.ready();
        assert_eq!(client.get(&second).code, 404);
        assert_eq!(
            client.get(SITE_PATH).body["configuration"]["multiport"],
            !reload_single
        );
        assert_eq!(client.get(&first).code, 200);
        let stored: Value = serde_json::from_slice(&fs::read(&working).unwrap()).unwrap();
        assert_eq!(stored["configuration"]["multiport"], !reload_single);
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
        assert_eq!(site.body["configuration"]["multiport"], !reload_single);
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
    let wait_for_result = |reload: &mut crate::management::HostReload| {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            match reload.poll() {
                Ok(false) => {
                    assert!(Instant::now() < until, "host reload did not finish");
                    thread::sleep(Duration::from_millis(2));
                }
                result => break result,
            }
        }
    };
    let mut reload = app.host_reload();
    let working = fixture.0.join("working/site/metadata.json");
    let original = fs::read(&working).unwrap();
    let mut draft: Value = serde_json::from_slice(&original).unwrap();
    assert!(
        draft
            .as_object_mut()
            .unwrap()
            .remove("configuration")
            .is_some()
    );
    let incomplete = serde_json::to_vec(&draft).unwrap();
    let selector = fs::read(fixture.0.join("state.json")).unwrap();
    fs::write(&working, &incomplete).unwrap();
    reload.begin().unwrap();
    assert_eq!(wait_for_result(&mut reload), Err(Fault::Invalid));
    assert_eq!(runtime.adoptions.load(Ordering::Acquire), 0);
    assert_eq!(fs::read(&working).unwrap(), incomplete);
    assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), selector);

    fs::write(&working, original).unwrap();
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
    assert_eq!(wait_for_result(&mut reload), Err(Fault::DurabilityUnknown));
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

/// The station owns durable completion, even when HTTP is not polled and the client exits.
fn station_reload(fixture: &Fixture) {
    let runtime = Arc::new(RuntimeFixture::default());
    let open = || {
        Coordinator::with_profile_inputs(
            fixture.managed_store().unwrap(),
            KeyId::new("example").unwrap(),
            "/api/v1",
            Arc::clone(&runtime),
            Arc::new(inputs()),
        )
        .unwrap()
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let app = open();
    let writer = app.station_writer();
    let ask = |body| rt.block_on(writer.reload(body)).unwrap();
    for invalid in [
        json!({"op":"desired"}),
        json!({"op":"boot","actor":"cli"}),
        json!({"op":"reload","request":"bad"}),
    ] {
        assert!(rt.block_on(writer.reload(invalid)).is_err());
    }
    let boot = ask(json!({"op":"boot"}))["boot"].clone();
    let request = rptadv_peer_support::working_files::transaction::new_identity()
        .unwrap()
        .to_string();
    let reload = json!({"op":"reload","boot":boot,"request":request});
    let receipt = json!({"op":"receipt","boot":boot,"request":request});
    assert_eq!(ask(receipt.clone()), json!({"error":"missing"}));
    let mut invalid = reload.clone();
    invalid["working_fingerprint"] = json!("forged");
    assert!(rt.block_on(writer.reload(invalid)).is_err());
    assert!(rt.block_on(writer.recover(reload.clone())).is_err());
    let working = fixture.0.join("working/site/metadata.json");
    let original = fs::read(&working).unwrap();
    let mut draft: Value = serde_json::from_slice(&original).unwrap();
    draft["configuration"]["name"] = json!("Standalone reload");
    fs::write(&working, serde_json::to_vec(&draft).unwrap()).unwrap();
    runtime.hold.store(true, Ordering::Release);
    rt.block_on(async {
        assert!(
            tokio::time::timeout(Duration::from_millis(100), writer.reload(reload.clone()))
                .await
                .is_err()
        );
    });
    assert_eq!(app.host_reload().begin(), Err(Fault::Conflict));
    assert_eq!(ask(receipt.clone()), json!({"error":"busy"}));
    let revision = runtime.confirm_pending();
    let until = Instant::now() + Duration::from_secs(5);
    let completed = json!({"state":"completed"});
    while ask(receipt.clone()) != completed {
        assert!(
            Instant::now() < until,
            "station did not retain the reload receipt"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        rt.block_on(writer.recover(receipt.clone())).unwrap(),
        json!({"error":"missing"})
    );
    // Alter working bytes again. The same request must only read its original receipt.
    fs::write(&working, b"invalid").unwrap();
    assert_eq!(ask(reload.clone()), completed);
    let mut next = reload.clone();
    next["request"] = json!(
        rptadv_peer_support::working_files::transaction::new_identity()
            .unwrap()
            .to_string()
    );
    assert_eq!(ask(next), json!({"error":"unavailable"}));
    drop(app);
    let reopened = open();
    let writer = reopened.station_writer();
    assert_eq!(
        rt.block_on(writer.reload(reload)).unwrap(),
        json!({"error":"precondition"})
    );
    assert_eq!(rt.block_on(writer.reload(receipt)).unwrap(), completed);
    assert_eq!(runtime.adoptions.load(Ordering::Acquire), 1);
    assert_eq!(
        runtime.observed().active_revision.as_deref(),
        Some(revision.as_str())
    );
}

fn pending_save(scenario: &mut Scenario<'_>) -> String {
    let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
    let (backup, revision, last_good) = scenario.serve(inputs(), |client, runtime| {
        let health = client.get("/api/v1/health/");
        let last_good = health.body["status"]["last_known_good"]
            .as_str()
            .unwrap()
            .to_owned();
        runtime.hold.store(true, Ordering::Release);
        let (report, diagnostic) = mpsc::channel();
        let (resume, preparation) = mpsc::channel();
        *runtime.report_slow_save.lock().unwrap() = Some(report);
        *runtime.resume_preparation.lock().unwrap() = Some(preparation);
        let edit = thread::scope(|scope| {
            let warning = scope.spawn(move || {
                let phase = diagnostic.recv_timeout(Duration::from_secs(4));
                resume.send(()).unwrap();
                assert_eq!(phase.unwrap(), "prepare station and site owners");
            });
            let edit = client.edit(
                "PUT",
                SITE_PATH,
                Some(&json!({"configuration":{
                    "name":"Pending site","inherit_from":null
                }})),
            );
            warning.join().unwrap();
            edit
        });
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
    revision
}

fn shutdown_pending_save(scenario: &mut Scenario<'_>) {
    let revision = pending_save(scenario);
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

/// Use the pending-save fixture and the real durable writer without serving HTTP.
fn station_recovery(scenario: &mut Scenario<'_>) {
    let revision = pending_save(scenario);
    let runtime = Arc::new(RuntimeFixture::default());
    let open = || {
        Coordinator::with_profile_inputs(
            scenario.fixture.managed_store().unwrap(),
            KeyId::new("example").unwrap(),
            "/api/v1",
            Arc::clone(&runtime),
            Arc::new(inputs()),
        )
        .unwrap()
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let app = open();
    let writer = app.station_writer();
    let ask = |body| rt.block_on(writer.recover(body)).unwrap();
    for invalid in [
        json!({"op":"health"}),
        json!({"op":"desired","actor":"cli"}),
        json!({"op":"receipt","boot":"bad","request":"bad"}),
        json!({"op":"apply","action":"reload_configuration"}),
    ] {
        assert!(rt.block_on(writer.recover(invalid)).is_err());
    }
    let desired = ask(json!({"op":"desired"}));
    assert_eq!(desired["revision"], revision);
    assert_eq!(desired["pending"], true);
    assert_eq!(desired["etag"].as_str().unwrap().len(), 66);
    let boot = &desired["boot"];
    let id = || {
        rptadv_peer_support::working_files::transaction::new_identity()
            .unwrap()
            .to_string()
    };
    let request = id();
    let apply = json!({"op":"apply","boot":boot,"request":request,
        "revision":revision,"etag":desired["etag"]});
    let receipt = json!({"op":"receipt","boot":boot,"request":request});
    assert_eq!(ask(receipt.clone()), json!({"error":"missing"}));
    for (field, bad) in [
        ("boot", id()),
        ("revision", id()),
        ("etag", format!("\"{}\"", "0".repeat(64))),
    ] {
        let mut stale = apply.clone();
        stale[field] = json!(bad);
        assert_eq!(ask(stale), json!({"error":"precondition"}));
    }
    assert_eq!(runtime.adoptions.load(Ordering::Acquire), 0);
    let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
    let guard = files.try_edit().unwrap();
    assert_eq!(ask(apply.clone()), json!({"error":"conflict"}));
    drop(guard);
    runtime.hold.store(true, Ordering::Release);
    rt.block_on(async {
        // Simulate the socket timing out while the native owner holds the adoption.
        assert!(
            tokio::time::timeout(Duration::from_millis(100), writer.recover(apply.clone()))
                .await
                .is_err()
        );
    });
    assert_eq!(ask(receipt.clone()), json!({"error":"busy"}));
    assert_eq!(runtime.confirm_pending(), revision);
    let deadline = Instant::now() + Duration::from_secs(5);
    let completed = json!({"state":"completed"});
    while ask(receipt.clone()) != completed {
        assert!(Instant::now() < deadline, "lost the writer's completion");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(ask(apply.clone()), completed);
    assert_eq!(ask(json!({"op":"desired"}))["pending"], false);
    let mut fresh = apply.clone();
    fresh["request"] = json!(id());
    assert_eq!(ask(fresh), json!({"error":"precondition"}));
    drop(app);
    assert_eq!(ask(receipt.clone()), json!({"error":"unavailable"}));
    let reopened = open();
    let writer = reopened.station_writer();
    assert_eq!(rt.block_on(writer.recover(receipt)).unwrap(), completed);
    assert_eq!(
        rt.block_on(writer.recover(apply)).unwrap(),
        json!({"error":"precondition"})
    );
    assert_eq!(runtime.adoptions.load(Ordering::Acquire), 1);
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

        // A recovered ledger may instead contain a newer durable draft for this request.
        // The old uncertain admission may replace only the exact predecessor it observed.
        let mut recovered: Value = serde_json::from_slice(&predecessor).unwrap();
        let restored = recovered["requests"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|row| row["request"] == id.to_string())
            .unwrap();
        restored["version"] = json!(
            rptadv_peer_support::working_files::transaction::new_identity()
                .unwrap()
                .to_string()
        );
        restored["configuration"] = json!({"submitted":false});
        let recovered = serde_json::to_vec(&recovered).unwrap();
        files
            .try_edit()
            .unwrap()
            .replace_operations(Some(&artifact_sha256(&predecessor)), &recovered, 1 << 20)
            .unwrap();
        let stale = client.send("PUT", &path, Some(("If-Match", etag)), Some(&whole));
        assert_eq!(
            (stale.code, stale.body["error"].as_str()),
            (412, Some("precondition_failed"))
        );
        assert_eq!(read_bytes(), recovered);

        // Reload a terminal receipt with the same submitted version as the cache.
        // Its terminal phase must keep the old fence from masking the preceding receipt.
        let request_row = |ledger: &Value| {
            ledger["requests"]
                .as_array()
                .unwrap()
                .iter()
                .position(|row| row["request"] == id.to_string())
                .unwrap()
        };
        let mut terminal: Value = serde_json::from_slice(&renamed).unwrap();
        let index = request_row(&terminal);
        terminal["requests"][index]["phase"] = json!("rejected");
        let publish = |before: &[u8], after: &Value| {
            files
                .try_edit()
                .unwrap()
                .replace_operations(
                    Some(&artifact_sha256(before)),
                    &serde_json::to_vec(after).unwrap(),
                    1 << 20,
                )
                .unwrap();
        };
        publish(&recovered, &terminal);
        assert_eq!(operation(client, json!({"submitted":false})).code, 200);
        assert_eq!(client.get(&path).body["receipt"]["state"], "rejected");

        let latest = read_bytes();
        let mut replayed: Value = serde_json::from_slice(&latest).unwrap();
        let old: Value = serde_json::from_slice(&predecessor).unwrap();
        let index = request_row(&replayed);
        replayed["requests"][index] = old["requests"][request_row(&old)].clone();
        publish(&latest, &replayed);
        assert_eq!(operation(client, json!({"submitted":false})).code, 200);
        assert_eq!(client.get(&path).body, saved.body);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), attempts);
    });
}

fn public_operation_drafts_preserve_receipts_at_storage_limits(
    client: &Client<'_>,
    runtime: &RuntimeFixture,
) {
    put(
        client,
        SITE_PATH,
        json!({"name":"Draft storage","inherit_from":null}),
    );
    let index = "/api/v1/operations/";
    let listing = client.get(index);
    let boot = listing.body["boot_id"].as_str().unwrap();
    let path = |n: u8| format!("{index}{boot}/fe770000-0000-4000-8000-{n:012x}/");
    let create = |n, body| client.send("PUT", &path(n), Some(("If-None-Match", "*")), Some(body));
    let small = json!({"configuration":{"submitted":false}});
    let prior = create(0, &small);
    assert_eq!(prior.code, 200);
    let prior_tag = client.etag(&path(0));

    // This isolated HAL case owns its process. A file-size refusal during staging
    // exercises the real write error before publication; sockets and pipes remain usable.
    let mut original = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the rlimit pointers are live and both process settings are restored
    // before inspecting the request result, including if the client unwinds.
    let failed = unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut original), 0);
        let old_handler = libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        assert_ne!(old_handler, libc::SIG_ERR);
        let limited = libc::rlimit {
            rlim_cur: 1,
            rlim_max: original.rlim_max,
        };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limited), 0);
        let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| create(1, &small)));
        let restored = libc::setrlimit(libc::RLIMIT_FSIZE, &original);
        assert_ne!(libc::signal(libc::SIGXFSZ, old_handler), libc::SIG_ERR);
        assert_eq!(restored, 0);
        reply
    }
    .unwrap();
    assert_eq!(
        (failed.code, failed.body["error"].as_str()),
        (503, Some("storage_fault"))
    );
    assert_eq!(client.get(&path(1)).code, 404);
    assert_eq!(client.etag(&path(0)), prior_tag);

    // Each valid, unsent message contains 65,536 four-byte Unicode scalars. Fifteen
    // drafts fit; sixteen exceed the 4 MiB receipt store while the ID count is well below 256.
    let large = json!({"configuration":{"submitted":false,"action":{
        "action":"message","destination":"local","message":"\u{1f4fb}".repeat(65_536)
    }}});
    for n in 1..=15 {
        let saved = create(n, &large);
        assert_eq!(
            (saved.code, saved.body["receipt"]["state"].as_str()),
            (200, Some("draft")),
            "draft {n}"
        );
    }
    let before = client.get(index);
    let full = create(16, &large);
    assert_eq!(
        (full.code, full.body["error"].as_str()),
        (413, Some("too_large"))
    );
    assert_eq!(client.get(&path(16)).code, 404);
    assert_eq!(client.get(index).body, before.body);
    assert_eq!(client.etag(&path(0)), prior_tag);

    let shortened = client.edit("PUT", &path(1), Some(&small));
    assert_eq!(shortened.code, 200);
    let retry = create(16, &large);
    assert_eq!(retry.code, 200);
    assert_eq!(retry.body["configuration"], large["configuration"]);
    assert_eq!(retry.body["receipt"]["state"], "draft");
    assert_eq!(runtime.dispatch_attempts.load(Ordering::Acquire), 0);
}

fn macro_draft_preserves_its_public_receipt_across_boots(scenario: &mut Scenario<'_>) {
    let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
    let read_ledger = || {
        files
            .try_edit()
            .unwrap()
            .read_operations(4 << 20)
            .unwrap()
            .unwrap()
    };
    let (path, public) = scenario.serve(inputs(), |client, runtime| {
        let created = operation(
            client,
            json!({
                "submitted": false,
                "action": {"action":"call_macro", "macro":"evening", "parameter":""}
            }),
        );
        assert_eq!(created.code, 200, "{}", created.body);
        assert_eq!(created.body["receipt"]["state"], "draft");
        assert_eq!(
            created.body["configuration"]["action"],
            json!({
                "action":"call_macro", "macro":"evening"
            })
        );
        let path = created.body["_links"]["self"]["href"]
            .as_str()
            .unwrap()
            .to_owned();
        let before = read_ledger();
        let tag = client.etag(&path);
        let rejected = client.send(
            "PATCH",
            &path,
            Some(("If-Match", &tag)),
            Some(
                &json!([{"op":"add", "path":"/configuration/action/parameter",
                "value":"x".repeat(16_385)}]),
            ),
        );
        assert_eq!(
            (rejected.code, rejected.body["error"].as_str()),
            (422, Some("invalid_resource"))
        );
        assert_eq!(client.get(&path).body, created.body);
        assert_eq!(read_ledger(), before);
        assert_eq!(runtime.dispatch_attempts.load(Ordering::Acquire), 0);
        (path, created.body)
    });

    scenario.serve(inputs(), |client, runtime| {
        let historical = client.get(&path);
        assert_eq!(historical.code, 200, "{}", historical.body);
        assert_eq!(historical.body, public);
        let update =
            json!([{"op":"replace", "path":"/configuration/action/macro", "value":"morning"}]);
        let expired = client.send(
            "PATCH",
            &path,
            Some(("If-Match", &historical.headers["etag"])),
            Some(&update),
        );
        assert_eq!(
            (expired.code, expired.body["error"].as_str()),
            (410, Some("expired_boot"))
        );
        assert_eq!(client.get(&path).body, public);
        assert_eq!(runtime.dispatch_attempts.load(Ordering::Acquire), 0);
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

fn operation_generation_changes(client: &Client<'_>, runtime: &RuntimeFixture) {
    first_edit(
        client,
        "PUT",
        SITE_PATH,
        json!({"configuration":{"name":"First site name","inherit_from":null}}),
    );
    let previous = runtime.observed().active_revision.unwrap();
    put(
        client,
        SITE_PATH,
        json!({"name":"Second site name","inherit_from":null}),
    );
    let alternate = port(client);
    let alternate: ResourceId = alternate
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let current = runtime.observed().active_revision.unwrap();
    assert_ne!(previous, current);
    runtime.install_site_owner();
    let submit = || {
        operation(
            client,
            json!({
                "submitted":true,"expected_active_revision":current,"targets":[SITE],
                "action":{"action":"set_transmit_inhibit","enabled":true}
            }),
        )
    };
    // A stale owner selection that names a different registered scope must not
    // record a submission or dispatch the requested operation.
    let index = "/api/v1/operations/";
    let before = client.get(index);
    *runtime.reported_operation_owner.lock().unwrap() = Some(ResourceScope::Port(alternate));
    let wrong_owner = submit();
    assert_eq!(
        (wrong_owner.code, wrong_owner.body["error"].as_str()),
        (409, Some("conflict"))
    );
    assert_eq!(client.get(index).body, before.body);
    assert_eq!(runtime.dispatch_attempts.load(Ordering::Relaxed), 0);

    for transition in [
        OperationTransition::Adopt(previous),
        OperationTransition::StopGeneration,
    ] {
        runtime.adopt(current.clone());
        *runtime.operation_transition.lock().unwrap() = Some(transition);
        let reply = submit();
        assert_eq!(reply.code, 200, "{}", reply.body);
        assert_eq!(
            reply.body["receipt"],
            json!({"state":"rejected","outcomes":[{"target":SITE,"outcome":"rejected"}]})
        );
        let path = reply.body["_links"]["self"]["href"].as_str().unwrap();
        assert_eq!(client.get(path).body, reply.body);
    }
    assert_eq!(runtime.dispatch_attempts.load(Ordering::Relaxed), 0);
    assert!(
        !runtime
            .domain
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .1
            .transmit_inhibited()
    );
}

fn operation_contention(scenario: &mut Scenario<'_>) {
    let store = scenario.fixture.managed_store().unwrap();
    let runtime = Arc::new(RuntimeFixture::default());
    assert!(matches!(
        Coordinator::with_profile_inputs(
            Arc::clone(&store),
            KeyId::new("example").unwrap(),
            "/api//v1",
            Arc::clone(&runtime),
            Arc::new(inputs()),
        ),
        Err(Fault::Invalid)
    ));
    assert_eq!(runtime.adoptions.load(Ordering::Acquire), 0);

    let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
    let backup = files.try_edit().unwrap();
    scenario.serve_with_store(store, inputs(), |client, runtime| {
        assert_eq!(client.get("/api/v1/operations/").code, 409);
        drop(backup);
        assert_eq!(client.get(DESIRED).code, 200);
        let snapshot = "/api/v1/status/snapshot/?site=true";
        assert!(live_status::wait_for(client, snapshot, |body| {
            body["boot_id"].is_string()
        }));
        let status = client.get(snapshot);
        let boot = status.body["boot_id"].as_str().unwrap();

        // A status reader can address its first draft before the operations index is available.
        let first = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
        let draft_path = format!("/api/v1/operations/{boot}/{first}/");
        let draft = client.send(
            "PUT",
            &draft_path,
            Some(("If-None-Match", "*")),
            Some(&json!({"configuration":{}})),
        );
        assert_eq!(draft.code, 200, "{}", draft.body);
        assert_eq!(draft.body["configuration"]["submitted"], false);
        assert_eq!(client.get(&draft_path).body, draft.body);
        let operations = client.get("/api/v1/operations/");
        assert_eq!(operations.code, 200);
        assert_eq!(operations.body["boot_id"], boot);
        assert!(
            operations.body["_links"]["item"]
                .as_array()
                .unwrap()
                .iter()
                .any(|link| link["href"] == draft_path)
        );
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
        // The staged runtime can refuse final preparation after the Apply request is frozen.
        let desired = client.get(DESIRED);
        assert_eq!(desired.code, 200);
        runtime.reject_credentials.store(true, Ordering::Release);
        let rejected = operation(
            client,
            json!({
                "submitted":true, "action":apply, "desired_etag":desired.headers["etag"]
            }),
        );
        assert_eq!(rejected.code, 200, "{}", rejected.body);
        assert_eq!(rejected.body["receipt"]["state"], "rejected");
        let rejected_path = rejected.body["_links"]["self"]["href"].as_str().unwrap();
        assert_eq!(client.get(rejected_path).body, rejected.body);
        assert_eq!(client.get(DESIRED).body, desired.body);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions);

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
        assert_eq!(client.get(rejected_path).body, rejected.body);
    });
}

fn reload_working(client: &Client<'_>) -> Reply {
    operation(
        client,
        json!({"submitted":true,"action":{"action":"reload_configuration"},"desired_etag":client.etag(DESIRED),"working_fingerprint":client.get(STORAGE).body["working_fingerprint"]}),
    )
}

/// Keep just the edited fixture file. Recovery through the controller now
/// imports an explicit operator correction with fresh preconditions.
fn prior_working(root: &Path, id: &str) -> impl FnOnce() + use<> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let files = WorkingFiles::open(root).unwrap();
    let guard = files.try_edit().unwrap();
    let snapshot = Transaction::new(&guard, LIMITS).inventory().unwrap();
    let (relative, bytes) = snapshot
        .files()
        .find(|(_, bytes)| serde_json::from_slice::<Value>(bytes).unwrap()["id"] == id)
        .expect("selected working file");
    let path = root.join("working").join(relative);
    let saved = bytes.to_owned();
    move || {
        let mut file = fs::File::options()
            .write(true)
            .truncate(true)
            .create(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        file.write_all(&saved).unwrap();
    }
}

fn adoption_receipt_during_public_hand_edit(scenario: &mut Scenario<'_>, expires: bool) {
    use std::{
        ffi::CString,
        io::Read,
        os::fd::{AsRawFd, FromRawFd},
        os::unix::ffi::OsStrExt,
    };

    let root = scenario.fixture.0.clone();
    let files = WorkingFiles::open(&root).unwrap();
    scenario.serve(inputs(), |client, runtime| {
        let last_good = client.get("/api/v1/health/").body["status"]["last_known_good"].clone();
        let adoptions = runtime.adoptions.load(Ordering::Acquire);
        runtime.hold.store(true, Ordering::Release);
        let save = client.edit(
            "PUT",
            SITE_PATH,
            Some(&json!({"configuration":{
                "name":"Published site", "inherit_from":null
            }})),
        );
        assert_eq!(save.code, 202, "{}", save.body);

        let guard = files.try_edit().unwrap();
        let metadata = root.join("working/site/metadata.json");
        let mut document: Value = serde_json::from_slice(&fs::read(&metadata).unwrap()).unwrap();
        document["configuration"]["name"] = json!("Operator's next site name");
        let draft = serde_json::to_vec(&document).unwrap();
        fs::write(&metadata, &draft).unwrap();

        // The idle listener reads its cached snapshot. Only the pending receipt writer opens
        // edit.lock while our independent guard is held and no further requests are submitted.
        // SAFETY: inotify_init1 returns a new owned descriptor on success.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        // SAFETY: ownership of this newly allocated descriptor transfers to the file.
        let mut watch = unsafe { fs::File::from_raw_fd(fd) };
        let path = CString::new(root.join("edit.lock").as_os_str().as_bytes()).unwrap();
        // SAFETY: the watch descriptor is open and the path is a live NUL-terminated string.
        let wd = unsafe {
            libc::inotify_add_watch(watch.as_raw_fd(), path.as_ptr(), libc::IN_CLOSE_NOWRITE)
        };
        assert!(wd >= 0, "{}", std::io::Error::last_os_error());

        let revision = runtime.confirm_pending();
        assert_eq!(save.body["desired_revision"], revision);
        // Each failed nonblocking flock closes the read-only file. Observe a second attempt
        // before releasing the guard, so this also distinguishes retry from immediate failure.
        for _ in 0..2 {
            let mut event = libc::pollfd {
                fd: watch.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll is given one initialized, writable pollfd.
            assert_eq!(
                unsafe { libc::poll(&mut event, 1, 2000) },
                1,
                "receipt writer did not retry edit.lock"
            );
            let mut record = [0u8; std::mem::size_of::<libc::inotify_event>()];
            watch.read_exact(&mut record).unwrap();
            assert_eq!(i32::from_ne_bytes(record[..4].try_into().unwrap()), wd);
            assert_eq!(
                u32::from_ne_bytes(record[4..8].try_into().unwrap()),
                libc::IN_CLOSE_NOWRITE
            );
        }
        let (activation, storage, expected_good) = if expires {
            let fault = (Some(revision.clone()), Fault::DurabilityUnknown);
            let until = Instant::now() + Duration::from_secs(8);
            while !runtime.inhibit_history.lock().unwrap().contains(&fault) {
                assert!(
                    Instant::now() < until,
                    "receipt remained pending under the editor lock"
                );
                thread::sleep(Duration::from_millis(10));
            }
            ("pending", "storage_fault", last_good)
        } else {
            ("confirmed", "external_edit", json!(revision))
        };
        drop(guard);
        assert!(live_status::wait_for(client, "/api/v1/health/", |body| {
            let status = &body["status"];
            status["active_revision"] == revision
                && status["desired_revision"] == revision
                && status["last_known_good"] == expected_good
                && status["historical_activation"] == activation
                && status["storage"] == storage
        }));
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions + 1);
        assert_eq!(fs::read(metadata).unwrap(), draft);
    });
}

fn reload_preserves_late_working_macro(scenario: &mut Scenario<'_>) {
    let macros = scenario.fixture.0.join("working/site/command/macros");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&macros)
        .unwrap();
    let late = macros.join("new-after-reload.json");
    let (receipt, desired) = scenario.serve(inputs(), |client, runtime| {
        put(
            client,
            SITE_PATH,
            json!({"name":"Working macro site", "inherit_from":null}),
        );
        let previous = client.get(DESIRED).body["desired_revision"].clone();
        let adoptions = runtime.adoptions.load(Ordering::Acquire);
        *runtime.late_working_edit.lock().unwrap() =
            Some((WorkingEditPoint::AfterPrepare, late.clone()));
        let rejected = reload_working(client);
        assert_eq!(rejected.code, 200, "{}", rejected.body);
        assert_eq!(rejected.body["receipt"]["state"], "rejected");
        let href = rejected.body["_links"]["self"]["href"].as_str().unwrap();
        assert_eq!(client.get(href).body, rejected.body);
        let status = &client.get("/api/v1/health/").body["status"];
        assert_eq!(status["active_revision"], previous);
        assert_eq!(status["desired_revision"], previous);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions);
        let preserved: Value = serde_json::from_slice(&fs::read(&late).unwrap()).unwrap();
        assert_eq!(preserved["key"], "late working edit");
        fs::remove_file(&late).unwrap();

        *runtime.late_working_edit.lock().unwrap() =
            Some((WorkingEditPoint::AfterDesiredRename, late.clone()));

        let reply = reload_working(client);
        assert_eq!(reply.code, 200, "{}", reply.body);
        assert_eq!(reply.body["receipt"]["state"], "indeterminate");
        // The receipt can reach the client before the writer releases the cached status view.
        assert!(live_status::wait_for(client, "/api/v1/health/", |body| {
            body["status"]["storage"] == "external_edit"
        }));
        let status = client.get("/api/v1/health/").body["status"].clone();
        let desired = status["desired_revision"].as_str().unwrap().to_owned();
        assert_ne!(status["desired_revision"], previous);
        assert_eq!(status["storage"], "external_edit");
        assert_eq!(status["historical_activation"], "pending");
        assert_eq!(status["active_revision"], previous);
        assert_eq!(status["last_known_good"], previous);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions);
        assert!(
            runtime
                .inhibit_history
                .lock()
                .unwrap()
                .contains(&(Some(desired.clone()), Fault::DurabilityUnknown))
        );
        (reply.body, desired)
    });

    scenario.serve(inputs(), |client, _| {
        let href = receipt["_links"]["self"]["href"].as_str().unwrap();
        let saved = client.get(href);
        assert_eq!(saved.code, 200);
        assert_eq!(saved.body, receipt);
        assert_eq!(client.get(DESIRED).body["desired_revision"], desired);
        assert_eq!(client.get(STORAGE).body["storage"], "external_edit");
        let macro_file: Value = serde_json::from_slice(&fs::read(&late).unwrap()).unwrap();
        assert_eq!(
            macro_file,
            json!({
                "kind":"macro", "key":"late working edit", "configuration":{"actions":[]}
            })
        );
    });
}

fn reload_preserves_late_activation_confirmation(scenario: &mut Scenario<'_>) {
    let root = scenario.fixture.0.clone();
    let files = WorkingFiles::open(&root).unwrap();
    let key = KeyId::new("example").unwrap();
    let (pending, working) = {
        let guard = files.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
        let selected = tx.inspect().unwrap();
        let (manifest, bytes) = prepared("awaiting-owner");
        tx.commit(
            Admission::Save {
                state: selected.digest,
            },
            &tx.inventory().unwrap(),
            &manifest,
            &[(SITE.parse().unwrap(), &bytes)],
            "88010a36-0761-47ce-9205-e817111530fd".parse().unwrap(),
        )
        .unwrap();
        tx.reconcile().unwrap();
        (tx.inspect().unwrap(), tx.inventory().unwrap().fingerprint())
    };
    assert_eq!(pending.state.activation, Activation::Pending);
    assert_ne!(
        pending.state.last_known_good.as_ref(),
        Some(&pending.state.desired)
    );

    scenario.serve(inputs(), |client, runtime| {
        let desired = client.get(DESIRED).body["desired_revision"].clone();
        let preparations = runtime.prepared_credentials.load(Ordering::Acquire);
        let adoptions = runtime.adoptions.load(Ordering::Acquire);
        *runtime.confirm_before_recovery.lock().unwrap() = Some(root.clone());

        let rejected = reload_working(client);
        assert_eq!(rejected.code, 200, "{}", rejected.body);
        assert_eq!(rejected.body["receipt"]["state"], "rejected");
        let href = rejected.body["_links"]["self"]["href"].as_str().unwrap();
        assert_eq!(client.get(href).body, rejected.body);
        assert_eq!(
            runtime.prepared_credentials.load(Ordering::Acquire),
            preparations
        );
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions);
        assert_eq!(client.get(DESIRED).body["desired_revision"], desired);
        {
            let guard = files.try_edit().unwrap();
            let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
            let confirmed = tx.inspect().unwrap();
            assert_ne!(confirmed.digest, pending.digest);
            assert_eq!(confirmed.state.activation, Activation::Confirmed);
            assert_eq!(confirmed.state.desired, pending.state.desired);
            assert_eq!(
                confirmed.state.last_known_good.as_ref(),
                Some(&pending.state.desired)
            );
            assert_eq!(tx.inventory().unwrap().fingerprint(), working);
        }

        let fresh = reload_working(client);
        assert_eq!(fresh.code, 200, "{}", fresh.body);
        assert_eq!(fresh.body["receipt"]["state"], "completed");
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions + 1);
        assert_ne!(client.get(DESIRED).body["desired_revision"], desired);
    });
}

fn recovery(s: &mut Scenario<'_>, reject_restore: bool) {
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
        let sensor_status = sensor_path.replacen("/configuration/", "/status/", 1);
        let observation = client.get(&sensor_status);
        assert_eq!(observation.code, 200);
        assert_eq!(observation.body["id"], sensor_id);
        assert_eq!(observation.body["status"]["owner_generation"], Value::Null);
        let tag = client.etag(DESIRED);
        assert!(
            client.get(STORAGE).body["working_fingerprint"].is_string(),
            "verified working state"
        );
        let selector = fs::read(root.join("state.json")).unwrap();
        if reject_restore {
            for choice in ["active","desired","last_known_good"] {
                let rejected = operation(client, json!({"submitted":true,"action":{"action":"restore_configuration"},
                    "restore":choice,"desired_etag":tag,"working_fingerprint":client.get(STORAGE).body["working_fingerprint"]}));
                assert_eq!(rejected.code, 422, "{}", rejected.body);
                assert_eq!(fs::read(root.join("state.json")).unwrap(), selector);
                assert_eq!(client.etag(DESIRED), tag);
            }
            return;
        }
        let invalid = reload_working(client);
        assert_eq!(invalid.code, 409, "{}", invalid.body);
        assert_eq!(fs::read(root.join("state.json")).unwrap(), selector);
        assert_eq!(client.etag(DESIRED), tag);
        assert_eq!(rt.adoptions.load(Ordering::Acquire), 0);
        fs::remove_file(root.join(format!("working/site/sensors/{sensor_id}.json"))).unwrap();
        let accepted = reload_working(client);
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
        assert_eq!(client.get(&sensor_status).code, 404);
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
    let credentials = format!("{account}credentials/");
    let prior = client.get(&account).body["configuration"].clone();
    let warning_count = rt.private_setting_warnings.load(Ordering::Acquire);
    let ignored = client.edit(
        "PATCH",
        &credentials,
        Some(&json!([{
            "op":"add",
            "path":"/configuration/credentials/password",
            "value":false
        }])),
    );
    assert_eq!(ignored.code, 202, "{}", ignored.body);
    client.ready();
    assert_eq!(
        rt.private_setting_warnings.load(Ordering::Acquire),
        warning_count + 1
    );
    assert_eq!(client.get(&account).body["configuration"], prior);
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
    let desired = client.etag(DESIRED);
    let missing = format!("{port}rx/unregistered/");
    let rejected = client.send(
        "PUT",
        &missing,
        Some(("If-Match", &client.etag(&local))),
        Some(&json!({"configuration":{"output_gain_db":-6}})),
    );
    assert_eq!(rejected.code, 404, "{}", rejected.body);
    assert_eq!(client.etag(DESIRED), desired);
    put(
        client,
        &site,
        json!({"processing":{
            "compressor":{"defaults":{"ratio":3,"makeup_gain_db":2,"timing":{"attack_ms":25}}},
            "multiband_limiter":{"defaults":{"ratio":4,"knee_db":7}}
        }}),
    );
    put(
        client,
        &local,
        json!({"processing":{"compressor":{
            "mid":{"ratio":3},"high":{"ratio":5,"knee_db":6,"timing":{"attack_ms":27}}
        }}}),
    );
    let doc = client.get(&effective(&local)).body;
    for (path, value, href) in [
        ("/processing/compressor/low/ratio", 3.0, &site),
        ("/processing/compressor/mid/ratio", 3.0, &local),
        ("/processing/compressor/high/ratio", 5.0, &local),
        ("/processing/compressor/low/timing/attack_ms", 25.0, &site),
        ("/processing/compressor/high/timing/attack_ms", 27.0, &local),
        ("/processing/compressor/low/makeup_gain_db", 2.0, &site),
        ("/processing/compressor/high/knee_db", 6.0, &local),
        ("/processing/multiband_limiter/mid/ratio", 4.0, &site),
        ("/processing/multiband_limiter/mid/knee_db", 7.0, &site),
    ] {
        assert_eq!(
            doc["effective"].pointer(path).and_then(Value::as_f64),
            Some(value)
        );
        assert_eq!(doc["meta"]["sources"][path]["href"], *href, "{path}");
        assert_eq!(client.get(href).code, 200);
    }
    for path in doc["meta"]["sources"].as_object().unwrap().keys() {
        assert!(doc["effective"].pointer(path).is_some(), "{path}");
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
        Some("/dev/serial/by-id/rptadv-fixture:1"),
        Some(":4532"),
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
    let (devices, _) = Fixture::new();
    let alias = devices.0.join("serial-alias");
    std::os::unix::fs::symlink(&slave, &alias).unwrap();
    let alias = alias.to_str().unwrap();
    let collection = format!("{SITE_PATH}devices/");
    let settings = |device: &str, baud| {
        json!({
            "key": format!("serial:{device}"),
            "configuration": {"type":"serial", "device":device, "baud":baud}
        })
    };
    let original = edit(client, "POST", &collection, settings(&slave, 9_600));
    let original = &original.headers["location"];
    let desired = client.etag(DESIRED);
    let conflict = client.edit("POST", &collection, Some(&settings(alias, 19_200)));
    assert_eq!(conflict.code, 409, "{}", conflict.body);
    assert_eq!(client.etag(DESIRED), desired);
    assert_eq!(
        client.get(&effective(original)).body["effective"]["baud"],
        9_600
    );
    let accepted = edit(client, "POST", &collection, settings(alias, 9_600));
    let authored = client.get(&accepted.headers["location"]);
    assert_eq!(authored.body["configuration"]["device"], alias);
    assert_eq!(authored.body["configuration"]["baud"], 9_600);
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

const FIXTURE_MAILBOX_PIN: &str = "053247";

fn provision_fixture_mailbox(client: &Client<'_>, number: &str, name: &str) -> Reply {
    client.edit(
        "POST",
        &format!("{SITE_PATH}mailboxes/"),
        Some(&json!({"key":number,"configuration":{
            "first_name":name,"callsign":"N0TEST","pin":FIXTURE_MAILBOX_PIN
        }})),
    )
}

pub(super) fn mailbox_plaintext_pin(client: &Client<'_>, fixture: &Fixture) {
    use rpt_advanced_core::config::{
        resources::profiles::credentials::CredentialSlot, verify_mailbox_pin,
    };
    const INITIAL: &str = FIXTURE_MAILBOX_PIN;
    const CHANGED: &str = "067824";
    let create = provision_fixture_mailbox(client, "749", "Test");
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
    let message = |owner: &str, key: &str, content: &str| {
        edit(
            client,
            "POST",
            &format!("{owner}telemetry/messages/"),
            json!({"key":key,"configuration":{"content":content}}),
        )
        .headers["location"]
            .clone()
    };
    let site_message = message(SITE_PATH, "station-notice", "Site notice");
    let closing = message(SITE_PATH, "closing-notice", "End of report");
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
    let finish = json!({"action":"message","destination":"local","message":"{ closing-notice }"});
    let actions = json!([say, pause, finish, say]);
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
                json!([{"href":source},{"href":closing}])
            );
        }
    };
    check(&site_message);
    let local_message = message(&port, "station-notice", "Port notice");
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
    let store_root = scenario.fixture.0.clone();
    let site_metadata = store_root.join("working/site/metadata.json");
    let _cleanup = RemoveVoiceRoot(root.clone());
    let _voice = crate::voice_storage::VoiceStore::open(root.clone(), Default::default()).unwrap();
    let managed = root.join("announcement-79519814-cc32-41c7-93f7-8326ba426edd.opus");
    let voicemail = root.join("a7804da2-2133-477a-be82-750eefcdf32d.opus");
    let custom = root.join("announcement-custom.opus");
    let symlink = root.join("announcement-c52883bd-66ed-47e3-ae53-e3c2f9ad06bf.opus");
    let catalogue = root.join("catalogue");
    fs::create_dir(&catalogue).unwrap();
    let alias = catalogue.join("shared-recording.opus");
    let external_alias = scenario.fixture.0.join("shared-recording.opus");
    fs::write(&managed, b"managed recording fixture").unwrap();
    fs::write(&voicemail, b"voicemail fixture").unwrap();
    fs::write(&custom, b"custom audio fixture").unwrap();
    std::os::unix::fs::symlink(&custom, &symlink).unwrap();
    std::os::unix::fs::symlink(&managed, &alias).unwrap();
    std::os::unix::fs::symlink(&managed, &external_alias).unwrap();
    let apply = |client: &Client<'_>| {
        operation(
            client,
            json!({
                "submitted":true, "action":{"action":"apply_configuration"},
                "desired_etag":client.etag(DESIRED)
            }),
        )
    };
    let completed = |receipt: Reply| {
        assert_eq!(receipt.code, 200, "{}", receipt.body);
        assert_eq!(receipt.body["receipt"]["state"], "completed");
    };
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
        let external = create("external-alias-clip", &external_alias);
        client.ready();
        assert!(managed.is_file(), "the external alias keeps the recording");
        let announcement = create("alias-clip", &alias);
        client.ready();
        assert_eq!(client.edit("DELETE", &external, None).code, 202);
        client.ready();
        assert!(managed.is_file(), "the catalogue alias keeps the recording");
        let shared = create("shared-clip", &managed);
        client.ready();
        fs::remove_file(&alias).unwrap();
        completed(apply(client));
        assert!(
            managed.is_file(),
            "the direct reference keeps the recording"
        );
        std::os::unix::fs::symlink(&managed, &alias).unwrap();
        assert_eq!(client.edit("DELETE", &shared, None).code, 202);
        client.ready();
        assert_eq!(client.get(&shared).code, 404);
        assert!(
            managed.is_file(),
            "the announcement still uses the shared recording"
        );

        let correct = prior_working(
            &store_root,
            announcement
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap(),
        );
        runtime.rollback.store(true, Ordering::Release);
        // Reject a change that drops the recording reference. Retain the
        // member ID so an operator can correct its working file and reload.
        let changed = client.edit(
            "PATCH",
            &announcement,
            Some(&json!([
                {"op":"replace","path":"/configuration/file","value":custom}
            ])),
        );
        assert_eq!(changed.code, 202, "{}", changed.body);
        let limit = Instant::now() + Duration::from_secs(5);
        while client.get("/api/v1/health/").body["status"]["historical_activation"] != "failed" {
            assert!(Instant::now() < limit, "expected confirmed rollback");
            thread::sleep(Duration::from_millis(4));
        }
        assert!(
            managed.is_file(),
            "last-known-good still uses the recording"
        );
        correct();
        assert_eq!(reload_working(client).body["receipt"]["state"], "completed");
        client.ready();
        runtime.hold.store(true, Ordering::Release);
        assert_eq!(client.edit("DELETE", &announcement, None).code, 202);
        let original = fs::read(&site_metadata).unwrap();
        let mut draft: Value = serde_json::from_slice(&original).unwrap();
        draft["configuration"]["name"] = json!("Unapplied operator edit");
        let draft = serde_json::to_vec(&draft).unwrap();
        fs::write(&site_metadata, &draft).unwrap();
        let revision = runtime.confirm_pending();
        assert!(live_status::wait_for(client, "/api/v1/health/", |body| {
            let status = &body["status"];
            status["active_revision"] == revision
                && status["historical_activation"] == "confirmed"
                && status["storage"] == "external_edit"
        }));
        assert_eq!(fs::read(&site_metadata).unwrap(), draft);
        assert!(managed.is_file(), "cleanup waits for the external edit");

        fs::write(&site_metadata, original).unwrap();
        completed(apply(client));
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
    scenario.serve(inputs(), |client, _| {
        fs::write(&managed, b"unreferenced recording").unwrap();
        completed(apply(client));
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
    let parked = scenario.fixture.0.join("test-parked-voice-directory");
    scenario.serve(inputs(), |client, runtime| {
        fs::write(&managed, b"unreferenced recording").unwrap();
        fs::rename(&retained, &held).unwrap();
        completed(apply(client));
        fs::rename(&held, &retained).unwrap();
        assert!(
            runtime
                .recording_cleanup_warning
                .swap(false, Ordering::AcqRel)
        );
        assert!(pinned.is_file() && managed.is_file());

        completed(apply(client));
        assert!(!runtime.recording_cleanup_warning.load(Ordering::Acquire));
        assert!(pinned.is_file());
        assert!(!managed.exists());

        // A temporarily unavailable recording directory does not undo an applied revision.
        fs::rename(&root, &parked).unwrap();
        fs::write(&root, b"unavailable recording directory").unwrap();
        let receipt = apply(client);
        let contents = fs::read(&root);
        fs::remove_file(&root).unwrap();
        fs::rename(&parked, &root).unwrap();
        completed(receipt);
        assert!(
            runtime
                .recording_cleanup_warning
                .swap(false, Ordering::AcqRel)
        );
        assert_eq!(contents.unwrap(), b"unavailable recording directory");
        assert!(pinned.is_file());
        completed(apply(client));
        assert!(!runtime.recording_cleanup_warning.load(Ordering::Acquire));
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
    runtime
        .speech_uploads_unavailable
        .store(true, Ordering::Release);
    let unavailable = client.get(catalogue);
    assert_eq!(unavailable.body["upload_supported"], false);
    let rejected = client.send("POST", catalogue, None, Some(&app("Example Sherpa voice")));
    assert_eq!(rejected.code, 503);
    assert_eq!(
        client.get(catalogue).body["_embedded"]["item"],
        unavailable.body["_embedded"]["item"]
    );
    runtime
        .speech_uploads_unavailable
        .store(false, Ordering::Release);

    let mut empty_model = app("Empty model");
    empty_model["configuration"]["bytes"] = json!(0);
    for (body, status) in [
        (app(""), 422),
        (app("Voice\0name"), 422),
        (empty_model, 422),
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
    for (index, field, value) in [
        (0_usize, "op", "replace"),
        (0, "path", "/chunk"),
        (1, "op", "replace"),
        (1, "path", "/model"),
    ] {
        let mut invalid = chunk(0, "YWJj");
        invalid[index][field] = json!(value);
        assert_eq!(client.edit("PATCH", member, Some(&invalid)).code, 422);
    }
    for invalid in [json!([]), chunk(0, "not-base64")] {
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
    let unchanged = client.get(member);
    assert_eq!(unchanged.headers["etag"].as_str(), initial_tag.as_str());
    assert_eq!(unchanged.body["offset"], 0);
    assert_eq!(unchanged.body["ready"], false);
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
    let last = thread::scope(|scope| {
        let (entered, verifying) = std::sync::mpsc::channel();
        let (release, resume) = std::sync::mpsc::channel();
        *runtime.speech_verification_pause.lock().unwrap() = Some((entered, resume));
        let upload = scope.spawn(|| {
            client.edit(
                "PUT",
                member,
                Some(&json!({"configuration":{"offset":3,"chunk":"ZGVm"}})),
            )
        });
        let wait = Duration::from_secs(10);
        verifying.recv_timeout(wait).unwrap();
        let pending = client.get(member);
        assert_eq!(pending.code, 200);
        assert_eq!(pending.body["offset"], 6);
        assert_eq!(pending.body["ready"], false);

        // Two new draft requests fit while the worker is verifying an earlier upload.
        let (done, replies) = std::sync::mpsc::channel();
        for name in ["Queued voice A", "Queued voice B", "Queued voice C"] {
            let done = done.clone();
            let draft = app(name);
            scope.spawn(move || {
                let reply = client.send("POST", catalogue, None, Some(&draft));
                done.send((name, reply)).unwrap();
            });
        }
        drop(done);
        let (unpublished, refused) = replies.recv_timeout(wait).unwrap();
        assert_eq!(refused.code, 409);
        assert_eq!(refused.body["error"], "conflict");
        drop(release);
        let applied = upload.join().unwrap();
        let queued: Vec<_> = replies.into_iter().collect();
        assert_eq!(queued.len(), 2);
        let collection = client.get(catalogue);
        let rows = collection.body["_embedded"]["item"].as_array().unwrap();
        assert!(!rows.iter().any(|row| row["name"] == unpublished));
        for (name, reply) in queued {
            assert_eq!(reply.code, 201);
            assert_eq!(reply.body["name"], name);
            assert_eq!(reply.body["ready"], false);
            assert!(rows.iter().any(|row| row["id"] == reply.body["id"]));
        }
        applied
    });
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
    assert_eq!(client.edit("DELETE", rejected_path, None).code, 409);
    assert_eq!(client.get(rejected_path).body, draft);

    let applied = operation(
        client,
        json!({"submitted":true,"action":{"action":"apply_configuration"},"desired_etag":client.etag(DESIRED)}),
    );
    assert_eq!(applied.code, 200, "{}", applied.body);
    assert_eq!(applied.body["receipt"]["state"], "completed");
    client.ready();

    // Reapply the confirmed revision while an editor holds its receipt writer out.
    // The durable selection remains confirmed; unfinished bookkeeping alone must retain the voice.
    let apply = || {
        operation(
            client,
            json!({"submitted":true,"action":{"action":"apply_configuration"},"desired_etag":client.etag(DESIRED)}),
        )
    };
    let files = WorkingFiles::open(store_root).unwrap();
    runtime.hold.store(true, Ordering::Release);
    thread::scope(|scope| {
        let applying = scope.spawn(apply);
        let until = Instant::now() + Duration::from_secs(5);
        while runtime.terminal.lock().unwrap().is_none() {
            assert!(
                !applying.is_finished() && Instant::now() < until,
                "Apply did not reach adoption"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let guard = files.try_edit().unwrap();
        runtime.confirm_pending();
        let uncertain = applying.join().unwrap();
        drop(guard);
        assert_eq!(uncertain.code, 503, "{}", uncertain.body);
        assert_eq!(uncertain.body["error"], "durability_unknown");
    });
    assert!(live_status::wait_for(client, "/api/v1/health/", |health| {
        health["status"]["historical_activation"] == "confirmed"
            && health["status"]["storage"] == "storage_fault"
    }));
    let prior = client.get(rejected_path);
    assert_eq!(client.edit("DELETE", rejected_path, None).code, 409);
    let retained = client.get(rejected_path);
    assert_eq!(retained.body, draft);
    assert_eq!(retained.headers["etag"], prior.headers["etag"]);

    let repaired = apply();
    assert_eq!(repaired.code, 200, "{}", repaired.body);
    assert_eq!(repaired.body["receipt"]["state"], "completed");
    assert_eq!(client.edit("DELETE", rejected_path, None).code, 204);
    assert_eq!(client.get(rejected_path).code, 404);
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
fn ignored_public_mailbox_does_not_hide_usable_configuration(scenario: &mut Scenario<'_>) {
    use crate::management::graph::{Graph, fresh};

    let mailboxes = [("701", "First"), ("702", "Duplicate")];
    let [selected, ignored]: [ResourceId; 2] = scenario.serve(inputs(), |client, _| {
        mailboxes.map(|(number, name)| {
            let created = provision_fixture_mailbox(client, number, name);
            assert_eq!(created.code, 201, "{}", created.body);
            client.ready();
            created.headers["location"]
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap()
                .parse()
                .unwrap()
        })
    });
    // Simulate hand-edited public ownership while preserving the admitted mailbox records.
    {
        let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
        let guard = files.try_edit().unwrap();
        let key = KeyId::new("example").unwrap();
        let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
        let previous = tx.inspect().unwrap();
        let mut graph = Graph::selected(&previous.desired);
        let registry = previous.desired.manifest().registry();
        let owner = fresh().unwrap().to_string();
        for (id, (_, name)) in [selected, ignored].into_iter().zip(mailboxes) {
            let binding = registry.by_id(id).unwrap();
            let fields = json!({"first_name":name,"callsign":"N0TEST","owner_account":owner});
            graph
                .replace(binding, fields.as_object().unwrap().clone())
                .unwrap();
        }
        tx.commit(
            Admission::Save {
                state: previous.digest,
            },
            &tx.inventory().unwrap(),
            &graph.manifest(fresh().unwrap()).unwrap(),
            &graph.changed(),
            fresh().unwrap(),
        )
        .unwrap();
        tx.reconcile().unwrap();
        tx.record_activation(&tx.inspect().unwrap(), Activation::Confirmed)
            .unwrap();
    }
    scenario.serve(inputs(), |client, _| {
        let absent = fresh().unwrap();
        for view in ["configuration", "effective"] {
            let mailbox = |id| client.get(&format!("/api/v1/{view}/site/mailboxes/{id}/"));
            let retained = mailbox(selected);
            assert_eq!(retained.code, 200, "{}", retained.body);
            assert_eq!(retained.body[view]["first_name"], "First");
            let duplicate = mailbox(ignored);
            assert_eq!(
                (duplicate.code, duplicate.body["error"].as_str()),
                (503, Some("unavailable"))
            );
            assert_eq!(mailbox(absent).code, 404);
        }
    });
}

fn sparse_protocol_defaults(scenario: &mut Scenario<'_>) {
    use crate::management::graph::{Graph, fresh};

    // A site manifest may reserve protocol identities before defaults are authored.
    let [asl, echo] = {
        let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
        let guard = files.try_edit().unwrap();
        let key = KeyId::new("example").unwrap();
        let tx = Transaction::new(&guard, LIMITS).with_write_key(&key);
        let selected = tx.inspect().unwrap();
        let mut graph = Graph::selected(&selected.desired);
        let site = ResourceScope::Site(selected.desired.manifest().registry().site_id());
        let ids = [ResourceKind::Allstarlink, ResourceKind::Echolink]
            .map(|kind| graph.ensure_section(site, kind).unwrap().id.to_string());
        tx.commit(
            Admission::Save {
                state: selected.digest,
            },
            &tx.inventory().unwrap(),
            &graph.manifest(fresh().unwrap()).unwrap(),
            &graph.changed(),
            fresh().unwrap(),
        )
        .unwrap();
        tx.reconcile().unwrap();
        tx.record_activation(&tx.inspect().unwrap(), Activation::Confirmed)
            .unwrap();
        ids
    };
    scenario.serve(inputs(), |client, _| {
        for (suffix, id) in [
            ("allstarlink", Some(asl.as_str())),
            ("echolink", Some(echo.as_str())),
            ("echolink/proxy", None),
            ("phone-patch", None),
        ] {
            for view in ["configuration", "effective"] {
                let path = format!("/api/v1/{view}/site/protocol-defaults/{suffix}/");
                let reply = client.get(&path);
                assert_eq!(reply.code, 200, "{path}: {}", reply.body);
                assert_eq!(reply.body.get("id").and_then(Value::as_str), id, "{path}");
                assert_eq!(reply.body[view], json!({}), "{path}");
                assert!(
                    reply.body["meta"].get("resource_version").is_none(),
                    "{path}"
                );
            }
        }

        let parent = format!("{SITE_PATH}protocol-defaults/echolink/");
        first_edit(
            client,
            "PUT",
            &parent,
            json!({"configuration":{"enabled":false}}),
        );
        let proxy = format!("{parent}proxy/");
        let read_proxy = || {
            let reply = client.get(&effective(&proxy));
            assert_eq!(reply.code, 200);
            reply.body
        };
        let absent = read_proxy();
        assert!(absent.get("id").is_none());
        assert_eq!(absent["effective"], json!({}));

        let configured = json!({"host":"relay.example.invalid","port":8200});
        first_edit(client, "PUT", &proxy, json!({"configuration":configured}));
        let populated = read_proxy();
        assert!(populated["id"].is_string());
        assert_eq!(populated["effective"], configured);

        first_edit(client, "PUT", &proxy, json!({"configuration":{}}));
        let cleared = read_proxy();
        assert_eq!(cleared["id"], populated["id"]);
        assert_eq!(cleared["effective"], json!({"host":"","port":8100}));

        let authored = format!("{SITE_PATH}protocol-defaults/allstarlink/");
        first_edit(
            client,
            "PUT",
            &authored,
            json!({"configuration":{"node_number":4242}}),
        );
        for view in ["configuration", "effective"] {
            let path = format!("/api/v1/{view}/site/protocol-defaults/allstarlink/");
            let reply = client.get(&path);
            assert_eq!(reply.code, 200, "{path}: {}", reply.body);
            assert_eq!(reply.body["id"], asl, "{path}");
            assert_eq!(reply.body[view]["node_number"], 4242, "{path}");
            assert!(reply.body["meta"]["resource_version"].is_string(), "{path}");
        }
    });
}

fn appliance_probe(client: &Client<'_>, runtime: &RuntimeFixture) {
    let probe = |method, path, header| {
        client.send_raw_with_identity(method, path, header, None, false, |command| {
            command
                .arg("--cert")
                .arg(client.pki.join("appliance-management-probe.pem"))
                .arg("--key")
                .arg(client.pki.join("appliance-management-probe.key"));
        })
    };
    let health = "/api/v1/health/";
    assert_eq!(probe("GET", "/api/v1/", None).code, 403);
    assert_eq!(
        probe(
            "PUT",
            health,
            Some(("Content-Type", "application/hal+json"))
        )
        .code,
        403
    );
    assert_eq!(
        probe(
            "GET",
            "/api/v1/operations/",
            Some(("Authorization", "Bearer rptadv_fixture"))
        )
        .code,
        403
    );
    assert_eq!(
        probe("GET", health, Some(("Accept", "text/plain"))).code,
        406
    );
    assert_eq!(probe("GET", "/api/v1/health/?page=1", None).code, 400);
    let previous = runtime.observed();
    let mut tags = Vec::new();
    for (ready, revision) in [
        (true, Some("adopted")),
        (false, Some("adopted")),
        (true, None),
    ] {
        {
            let mut live = runtime.observed.lock().unwrap();
            live.status_ready = ready;
            live.active_revision = revision.map(str::to_owned);
        }
        let reply = probe("GET", health, None);
        assert_eq!(reply.code, 200);
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body["_links"]["self"]["href"], health);
        assert_eq!(
            body["status"],
            json!({"ready":ready && revision.is_some(),"active_revision":revision})
        );
        assert_eq!(body.as_object().unwrap().len(), 2);
        tags.push(reply.headers["etag"].clone());
    }
    assert_ne!(tags[0], tags[1]);
    assert_ne!(tags[1], tags[2]);
    *runtime.observed.lock().unwrap() = previous;
    assert!(
        client.get(health).body["status"]
            .get("historical_activation")
            .is_some()
    );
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
    let snapshot = "/api/v1/status/snapshot/?site=true";
    assert_eq!(client.get(snapshot).code, 200);
    assert_eq!(
        client.send("POST", snapshot, None, Some(&json!({}))).code,
        405
    );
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
    let selector = fs::read(fixture.0.join("state.json")).unwrap();
    drop(guard);
    let runtime = Arc::new(RuntimeFixture::default());
    let start = || {
        let backup = reader.try_edit().unwrap();
        let store = fixture.managed_store().unwrap();
        drop(backup);
        let coordinator = Coordinator::for_service(
            store,
            KeyId::new("example").unwrap(),
            Arc::clone(&runtime),
            Arc::new(inputs()),
        )
        .unwrap();
        // Join the sole scheduled worker. This runtime fixture confirms adoption synchronously.
        drop(coordinator);
    };

    runtime.reject_credentials.store(true, Ordering::Release);
    start();
    assert_eq!(runtime.prepared_credentials.load(Ordering::Acquire), 1);
    assert_eq!(runtime.adoptions.load(Ordering::Acquire), 0);
    assert!(runtime.observed().active_revision.is_none());
    assert!(
        runtime
            .inhibit_history
            .lock()
            .unwrap()
            .contains(&(None, Fault::Conflict))
    );
    assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), selector);

    if !migrate {
        let directory = fixture.0.join("working/site/command/macros");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .unwrap();
        let late = directory.join("cold-start-edit.json");
        *runtime.late_working_edit.lock().unwrap() =
            Some((WorkingEditPoint::BeforeFinalInspection, late.clone()));
        start();
        assert!(late.is_file());
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), 0);
        assert_eq!(fs::read(fixture.0.join("state.json")).unwrap(), selector);
        let guard = reader.try_edit().unwrap();
        let inspection = Transaction::new(&guard, LIMITS).inspect().unwrap();
        assert_eq!(inspection.status, StartupStatus::ExternalEdit);
        assert_eq!(inspection.state.desired, before);
        drop(guard);
        fs::remove_file(late).unwrap();
    }

    start();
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

fn cold_start_bookkeeping_repair(scenario: &mut Scenario<'_>) {
    let store = scenario.fixture.managed_store().unwrap();
    let reader = WorkingFiles::open(&scenario.fixture.0).unwrap();
    let start = |runtime| {
        Coordinator::for_service(
            Arc::clone(&store),
            KeyId::new("example").unwrap(),
            runtime,
            Arc::new(inputs()),
        )
        .unwrap()
    };

    let runtime = Arc::new(RuntimeFixture::default());
    runtime.hold.store(true, Ordering::Release);
    let app = start(Arc::clone(&runtime));
    let until = Instant::now() + Duration::from_secs(8);
    while runtime.adoptions.load(Ordering::Acquire) == 0 {
        assert!(
            Instant::now() < until,
            "cold start never requested adoption"
        );
        thread::sleep(Duration::from_millis(2));
    }

    // A cooperating reader holds its snapshot through shutdown and the final receipt.
    let guard = reader.try_edit().unwrap();
    let revision = runtime.confirm_pending();
    drop(app);
    assert!(
        runtime
            .inhibit_history
            .lock()
            .unwrap()
            .contains(&(Some(revision.clone()), Fault::DurabilityUnknown))
    );
    let selected = Transaction::new(&guard, LIMITS).inspect().unwrap();
    assert_eq!(selected.status, StartupStatus::Ready);
    assert_eq!(selected.state.activation, Activation::Confirmed);
    assert_eq!(selected.state.desired.revision.as_str(), revision);
    drop(guard);

    // The checkpoint on disk is still confirmed. The retained store owner remembers
    // that the later confirmation could not be recorded and must wait for an explicit Apply.
    let retry = Arc::new(RuntimeFixture::default());
    drop(start(Arc::clone(&retry)));
    assert_eq!(retry.adoptions.load(Ordering::Acquire), 0);
    assert!(
        retry
            .inhibit_history
            .lock()
            .unwrap()
            .contains(&(None, Fault::Unavailable))
    );

    scenario.serve_with_store(store, inputs(), |client, runtime| {
        let status = client.get("/api/v1/health/").body["status"].clone();
        assert_eq!(status["storage"], "storage_fault");
        assert_eq!(status["historical_activation"], "confirmed");
        assert_eq!(status["desired_revision"], revision);
        let response = operation(
            client,
            json!({
                "submitted":true, "action":{"action":"apply_configuration"},
                "desired_etag":client.etag(DESIRED)
            }),
        );
        assert_eq!(response.code, 200, "{}", response.body);
        assert_eq!(response.body["receipt"]["state"], "completed");
        let status = client.get("/api/v1/health/").body["status"].clone();
        assert_eq!(status["storage"], "ready");
        assert_eq!(status["active_revision"], revision);
        assert_eq!(status["last_known_good"], revision);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), 1);
    });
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

// These cases exercise a Product instance with the separately packaged frontend.
// The disposable launcher supplies only operator credentials, never the API server key.
struct PairedScenario<'a> {
    fixture: &'a Fixture,
    client: Client<'a>,
    profile: Value,
}

pub(super) fn run_paired(case: &str, fixture: &Fixture, profile_path: &Path) {
    let profile: Value = serde_json::from_slice(&fs::read(profile_path).unwrap()).unwrap();
    let address: std::net::SocketAddr = profile["listen"].as_str().unwrap().parse().unwrap();
    assert!(address.ip().is_loopback());
    let scenario = PairedScenario {
        fixture,
        client: Client {
            pki: profile_path.parent().unwrap(),
            port: address.port(),
            proxy: None,
        },
        profile,
    };
    match case {
        "standalone-operator-dtmf" => native::operator_dtmf::run(&scenario),
        "standalone-managed-commissioning"
        | "standalone-managed-commissioning-audio-shapes"
        | "standalone-managed-commissioning-serial" => {
            native::managed_commissioning::run(&scenario, case)
        }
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
        | "native-private-wideband-l16"
        | "native-private-unowned-mailbox"
        | "native-private-mailbox-suspended"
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
        "standalone-managed-phone-prompt-clock"
        | "standalone-managed-phone-login-timers"
        | "standalone-managed-phone-login-barge"
        | "standalone-managed-phone-mix-minus" => native::managed_phone_incoming::run(&scenario),
        "managed-bootstrap"
        | "managed-bootstrap-webrtc"
        | "managed-maintenance"
        | "managed-offline-first"
        | "inspection-r1" => native::bootstrap(&scenario),
        _ => panic!("unexpected separate API fixture case {case}"),
    }
}

pub(super) fn run(
    case: &str,
    fixture: &Fixture,
    listener: &ReviewListener,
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
        "retired-restore" | "reload" => recovery(&mut scenario, case == "retired-restore"),
        "reload-preserves-late-working-macro" => reload_preserves_late_working_macro(&mut scenario),
        "reload-preserves-late-activation-confirmation" => {
            reload_preserves_late_activation_confirmation(&mut scenario)
        }
        "adoption-receipt-waits-for-public-hand-edit" => {
            adoption_receipt_during_public_hand_edit(&mut scenario, false)
        }
        "adoption-receipt-expires-during-public-hand-edit" => {
            adoption_receipt_during_public_hand_edit(&mut scenario, true)
        }
        "echo" => scenario.serve(inputs(), echo),
        "audio" => scenario.serve(inputs(), |c, _| audio(c)),
        "equipment-devices" => scenario.serve(inputs(), |c, _| equipment_devices(c)),
        "equipment-inventory" => scenario.serve(inputs(), |c, _| equipment_inventory::read(c)),
        "native-commissioning-device-claims" => {
            crate::host::Host::fixture_commissioning_device_claims()
        }
        "account-profile" => account_profile::run(&mut scenario),
        "commissioning" => commissioning::run(&mut scenario),
        "operation-contention" => operation_contention(&mut scenario),
        "operation-generation-changes" => scenario.serve(inputs(), operation_generation_changes),
        "public-operation-drafts-preserve-receipts-at-storage-limits" => scenario.serve(
            inputs(),
            public_operation_drafts_preserve_receipts_at_storage_limits,
        ),
        "macro-draft-preserves-its-public-receipt-across-boots" => {
            macro_draft_preserves_its_public_receipt_across_boots(&mut scenario)
        }
        "full-operation-ledger" => full_operation_ledger(&mut scenario),
        "uncertain-draft-submission" => uncertain_draft_submission(&mut scenario),
        "host-reload-lost-confirmation" => host_reload_lost_confirmation(fixture),
        "station-reload" => station_reload(fixture),
        "station-recovery" => station_recovery(&mut scenario),
        "shutdown-pending-save" => shutdown_pending_save(&mut scenario),
        "single-port-mode" => scenario.serve(inputs(), single_port_mode),
        "legacy-multiport-mode" | "legacy-multiport-reload-single" => {
            legacy_multiport_mode(&mut scenario, case == "legacy-multiport-reload-single")
        }
        "appliance-probe" => scenario.serve(inputs(), appliance_probe),
        "schemas" => scenario.serve(inputs(), |c, _| schemas(c)),
        "sparse-protocol-defaults" => sparse_protocol_defaults(&mut scenario),
        "ignored-public-mailbox-does-not-hide-usable-configuration" => {
            ignored_public_mailbox_does_not_hide_usable_configuration(&mut scenario)
        }
        #[cfg(target_os = "linux")]
        "managed-voice-promotion" => {
            let store = scenario.fixture.managed_store().unwrap();
            scenario.serve_with_coordinator(store, inputs(), managed_voice_promotion::run)
        }
        "speech-voices" => {
            let root = scenario.fixture.0.clone();
            scenario.serve(inputs(), |client, runtime| {
                speech_voices(client, runtime, &root)
            })
        }
        "speech-voice-queue-shutdown" => speech_voice_queue_shutdown(&mut scenario),
        "speech-voice-commit-shutdown" => speech_voice_commit_shutdown(&mut scenario),
        "native-gap83-speech-voice-published-shutdown" => {
            speech_voice_commit_shutdown_inner(&mut scenario, true)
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
        "snapshot-contention" => live_status::snapshot_contention(&mut scenario),
        "snapshot-shutdown" => live_status::snapshot_shutdown(&mut scenario),
        "snapshot-abandoned" => live_status::snapshot_abandoned(&mut scenario),
        "snapshot-abandoned-after-projection" => {
            live_status::snapshot_abandoned_after_projection(&mut scenario)
        }
        "snapshot-shutdown-after-projection" => {
            live_status::snapshot_shutdown_after_projection(&mut scenario)
        }
        "store-writer-disconnected" => live_status::store_writer_disconnected(&mut scenario),
        "snapshot-paging" => scenario.serve(inputs(), live_status::paging),
        "maintenance-lease" => scenario.serve(inputs(), maintenance::read),
        "native-maintenance-session" => native::run(&mut scenario, case),
        "poll" => scenario.serve(inputs(), |c, rt| poll(c, fixture, rt)),
        "managed-backup-first" | "managed-migrate-radio-interface" => {
            first_cold_start_after_backup(fixture, case == "managed-migrate-radio-interface")
        }
        "cold-start-requires-explicit-bookkeeping-repair" => {
            cold_start_bookkeeping_repair(&mut scenario)
        }
        "public-pending-backup" => public_pending_after_backup(&mut scenario),
        "inspection-after-reconciliation" => native::inspection_after_reconciliation(&scenario),
        "managed-external-api" => native::external_api(&scenario),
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

fn speech_voice_queue_shutdown(scenario: &mut Scenario<'_>) {
    const CATALOGUE: &str = "/api/v1/speech/voices/";
    const NAME: &str = "Voice abandoned at shutdown";
    let store = scenario.fixture.managed_store().unwrap();
    let runtime = Arc::new(RuntimeFixture::default());
    let app = Coordinator::with_profile_inputs(
        store,
        KeyId::new("example").unwrap(),
        "/api/v1",
        runtime.clone(),
        Arc::new(inputs()),
    )
    .unwrap();
    scenario.listener.poll(&app, scenario.inbox);
    let (arrival, waiting) = std::sync::mpsc::channel();
    *runtime.voice_request_arrival.lock().unwrap() = Some(arrival);
    let client = scenario.client;
    let draft = json!({"configuration":{"name":NAME,"bytes":6,"model_config":{"audio":{"sample_rate":16000}}}});
    thread::scope(|scope| {
        let pending = scope.spawn(|| {
            client.send_raw_as_account("POST", CATALOGUE, None, Some(&draft), None, None)
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            scenario.listener.poll(&app, scenario.inbox);
            if waiting.try_recv().is_ok() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "voice worker did not admit draft"
            );
            thread::sleep(Duration::from_millis(1));
        }
        drop(app);
        let reply = pending.join().unwrap();
        assert_eq!(reply.code, 503);
        assert!(reply.body.is_empty());
    });

    // Reopen the same disposable store; a rejected queued draft cannot have
    // been committed or appear in the catalogue.
    let reopened = Coordinator::with_profile_inputs(
        scenario.fixture.managed_store().unwrap(),
        KeyId::new("example").unwrap(),
        "/api/v1",
        Arc::new(RuntimeFixture::default()),
        Arc::new(inputs()),
    )
    .unwrap();
    scenario.listener.poll(&reopened, scenario.inbox);
    thread::scope(|scope| {
        let read = scope.spawn(|| client.get(CATALOGUE));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !read.is_finished() {
            scenario.listener.poll(&reopened, scenario.inbox);
            assert!(Instant::now() < deadline, "voice catalogue did not recover");
            thread::sleep(Duration::from_millis(1));
        }
        let response = read.join().unwrap();
        assert_eq!(response.code, 200);
        let rows = response.body["_embedded"]["item"].as_array().unwrap();
        assert!(!rows.iter().any(|row| row["name"] == NAME));
    });
}

fn speech_voice_commit_shutdown(scenario: &mut Scenario<'_>) {
    speech_voice_commit_shutdown_inner(scenario, false);
}

fn speech_voice_commit_shutdown_inner(scenario: &mut Scenario<'_>, after_commit: bool) {
    const CATALOGUE: &str = "/api/v1/speech/voices/";
    let store = scenario.fixture.managed_store().unwrap();
    let runtime = Arc::new(RuntimeFixture::default());
    let app = Coordinator::with_profile_inputs(
        store,
        KeyId::new("example").unwrap(),
        "/api/v1",
        runtime.clone(),
        Arc::new(inputs()),
    )
    .unwrap();
    #[cfg(target_os = "linux")]
    if after_commit {
        let publisher = crate::media::speech_control::Publisher::default();
        app.install_voice_promotions(publisher.promotions());
    }
    scenario.listener.poll(&app, scenario.inbox);
    let client = scenario.client;
    let draft = json!({"configuration":{"name":"Interrupted model verification","bytes":6,"model_config":{"audio":{"sample_rate":16000}}}});
    let created = thread::scope(|scope| {
        let request = scope.spawn(|| client.send("POST", CATALOGUE, None, Some(&draft)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !request.is_finished() {
            scenario.listener.poll(&app, scenario.inbox);
            assert!(Instant::now() < deadline, "draft was not created");
            thread::sleep(Duration::from_millis(1));
        }
        request.join().unwrap()
    });
    assert_eq!(created.code, 201);
    assert_eq!(created.body["ready"], false);
    let member = &created.headers["location"];
    let etag = &created.headers["etag"];
    let (arrival, waiting) = std::sync::mpsc::channel();
    if after_commit {
        *runtime.voice_committed_arrival.lock().unwrap() = Some(arrival);
    } else {
        runtime
            .voice_request_after_verification
            .store(true, Ordering::Release);
        *runtime.voice_request_arrival.lock().unwrap() = Some(arrival);
    }
    let chunk = json!({"configuration":{"offset":0,"chunk":"YWJjZGVm"}});
    thread::scope(|scope| {
        let upload = scope.spawn(|| {
            client.send_raw_as_account(
                "PUT",
                member,
                Some(("If-Match", etag)),
                Some(&chunk),
                None,
                None,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            scenario.listener.poll(&app, scenario.inbox);
            if waiting.try_recv().is_ok() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "voice upload did not finish verification"
            );
            thread::sleep(Duration::from_millis(1));
        }
        drop(app);
        let refused = upload.join().unwrap();
        assert_eq!(refused.code, if after_commit { 200 } else { 503 });
    });

    // The selected shutdown boundary determines whether durable promotion completed.
    // Before commit the bytes remain a draft; after commit the model is ready.
    let reopened = Coordinator::with_profile_inputs(
        scenario.fixture.managed_store().unwrap(),
        KeyId::new("example").unwrap(),
        "/api/v1",
        Arc::new(RuntimeFixture::default()),
        Arc::new(inputs()),
    )
    .unwrap();
    scenario.listener.poll(&reopened, scenario.inbox);
    thread::scope(|scope| {
        let read = scope.spawn(|| client.get(member));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !read.is_finished() {
            scenario.listener.poll(&reopened, scenario.inbox);
            assert!(Instant::now() < deadline, "voice draft did not recover");
            thread::sleep(Duration::from_millis(1));
        }
        let response = read.join().unwrap();
        assert_eq!(response.code, 200);
        assert_eq!(response.body["offset"], 6);
        assert_eq!(response.body["ready"], after_commit);
        if after_commit {
            eprintln!("ACTUAL_DURABLE_SPEECH_UPLOAD_SURVIVED_SHUTDOWN");
        }
    });
}

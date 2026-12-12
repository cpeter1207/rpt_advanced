//! Exercise commissioned port ownership through the guarded store and real HAL routes.
use super::*;
use crate::management::access::{Access, AccessProvisioning};
use std::{io::Read, os::unix::net::UnixListener};

pub(super) const ACCOUNT: &str = "aa1d1fa8-0dd6-408e-a6a9-497c4c6de40a";
const COLLECTION: &str = "/api/v1/commissioning/";

pub(super) fn broker(listener: UnixListener, stopping: &AtomicBool) {
    while !stopping.load(Ordering::Acquire) {
        let Ok((mut connection, _)) = listener.accept() else {
            thread::sleep(Duration::from_millis(1));
            continue;
        };
        let mut data = Vec::new();
        connection.read_to_end(&mut data).unwrap();
        let request: Value = serde_json::from_slice(&data).unwrap();
        assert!(matches!(request["op"].as_str(), Some("get" | "authority")));
        let account = json!({"result":{
            "username":"commissioner", "managed":false, "account_id":ACCOUNT, "enabled":true,
            "roles":[], "role_groups":[], "revision":"1", "effective_grants":[
                {"permission":"web_console"}, {"permission":"port_management"}, {"permission":"port_configuration"},
                {"permission":"radio_listen"}, {"permission":"radio_ptt"}, {"permission":"site_administration"}
            ]
        }});
        connection
            .write_all(&serde_json::to_vec(&account).unwrap())
            .unwrap();
    }
}

pub(super) fn run(scenario: &mut Scenario<'_>) {
    let socket = scenario.fixture.0.join("commissioner.sock");
    let broker_listener = UnixListener::bind(&socket).unwrap();
    broker_listener.set_nonblocking(true).unwrap();
    let access: AccessProvisioning = serde_json::from_value(json!({
        "account_socket":socket, "issuer":"https://fixture.local/realms/test"
    }))
    .unwrap();
    let runtime = Arc::new(RuntimeFixture::default());
    runtime.commissioning_enabled.store(true, Ordering::Release);
    let app = Coordinator::for_service_with_access(
        scenario.fixture.managed_store().unwrap(),
        KeyId::new("example").unwrap(),
        Arc::clone(&runtime),
        Arc::new(inputs()),
        None,
        Some(Arc::new(Access::new(access))),
        None,
    )
    .unwrap();
    let stopping = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| broker(broker_listener, &stopping));
        scope.spawn(|| {
            while !stopping.load(Ordering::Acquire) {
                if !app.poll_listener(scenario.listener, scenario.inbox) {
                    thread::sleep(Duration::from_millis(1));
                }
            }
        });
        let _stop = Stop(&stopping);
        let browser = format!("commissioner+{ACCOUNT}");
        let send = |method: &str, path: &str, etag: Option<&str>, body: Option<Value>| {
            scenario.client.send_as_account(
                method,
                path,
                etag.map(|tag| ("If-Match", tag)),
                body.as_ref(),
                Some("console-commissioner"),
                Some(&browser),
            )
        };
        let root = send("GET", "/api/v1/", None, None);
        assert_eq!(root.body["_links"]["rpt:commissioning"]["href"], COLLECTION);
        let description = root.body["_links"]["describedby"]["href"].as_str().unwrap();
        let api = send("GET", description, None, None);
        let schema = |path: &str| {
            let reference = api.body["paths"][path]["post"]["requestBody"]["content"]
                ["application/hal+json"]["schema"]["$ref"].as_str().unwrap();
            let reply = send("GET", reference, None, None);
            assert_eq!(reply.code, 200, "{}", reply.body);
            reply.body
        };
        let acquire = schema("/commissioning/");
        assert_eq!(acquire["oneOf"][0]["required"], json!(["existing_port"]));
        assert_eq!(acquire["oneOf"][1]["required"], json!(["interface_id"]));
        assert_eq!(acquire["oneOf"][2]["required"], json!(["manual"]));
        assert!(
            acquire["oneOf"]
                .as_array()
                .unwrap()
                .iter()
                .all(|part| part["additionalProperties"] == false)
        );
        let command = schema("/commissioning/{session}/");
        assert_eq!(
            command["oneOf"][1]["properties"]["kind"]["enum"],
            json!([
                "noise",
                "cos",
                "squelch",
                "voice",
                "dtmf",
                "dtmf_full",
                "ctcss",
                "receive"
            ])
        );
        let channel = &command["oneOf"][4]["properties"]["channel"];
        assert_eq!(channel["properties"]["rx_hz"]["multipleOf"], 100);
        assert_eq!(channel["properties"]["squelch"]["maximum"], 8);
        let inventory = send("GET", COLLECTION, None, None);
        assert_eq!(inventory.code, 200, "{}", inventory.body);
        assert_eq!(inventory.body["site_mode_writable"], true);
        assert_eq!(
            inventory.body["port_modes"],
            json!(["simplex", "simplex_repeater", "repeater"])
        );
        assert_eq!(inventory.body["interfaces"][0]["available"], true);
        let selector = inventory.body["interfaces"][0]["id"].as_str().unwrap();
        let unknown = "f49c24c3-6c52-4a6b-942f-a8bd4eb56c50";
        for (selection, status) in [
            (json!({"interface_id":""}), 422),
            (json!({"interface_id":"unknown-radio"}), 404),
            (json!({"existing_port":unknown}), 404),
            (
                json!({"interface_id":selector,"ignored":"x".repeat(8192)}),
                413,
            ),
        ] {
            let rejected = send("POST", COLLECTION, None, Some(selection));
            assert_eq!(rejected.code, status, "{}", rejected.body);
        }

        let monitor = send(
            "POST",
            COLLECTION,
            None,
            Some(json!({
                "interface_id":selector, "preset":"all_scan_radioless",
            })),
        );
        assert_eq!(monitor.code, 201, "{}", monitor.body);
        assert_eq!(monitor.body["settings"]["mode"], "simplex");
        assert_eq!(monitor.body["settings"]["cos_source"], "hardware");
        let monitor_path = &monitor.headers["location"];
        let monitor_etag = &monitor.headers["etag"];
        for command in [
            json!({"action":"measure", "kind":"noise"}),
            json!({"action":"measure", "kind":"squelch"}),
            json!({"action":"settings", "settings":{"rx_tone_family":"ctcss"}}),
            json!({"action":"settings", "settings":{"tx_tone_family":"dcs"}}),
            json!({"action":"settings", "settings":{"mode":"simplex_repeater"}}),
        ] {
            let rejected = send("POST", monitor_path, Some(monitor_etag), Some(command));
            assert_eq!(rejected.code, 422, "{}", rejected.body);
        }
        let microphone = send(
            "POST",
            monitor_path,
            Some(monitor_etag),
            Some(json!({
                "action":"measure", "kind":"voice",
            })),
        );
        assert_eq!(microphone.code, 200, "{}", microphone.body);
        assert_eq!(microphone.body["result"]["kind"], "voice");
        assert_eq!(
            send(
                "DELETE",
                monitor_path,
                Some(&microphone.headers["etag"]),
                None
            )
            .code,
            204
        );
        assert_eq!(
            runtime
                .commissioning_measurements
                .lock()
                .unwrap()
                .drain(..)
                .collect::<Vec<_>>(),
            [(commissioning_fixture::Measurement::Voice, false)],
        );

        let opened = send(
            "POST",
            COLLECTION,
            None,
            Some(json!({"interface_id":selector})),
        );
        assert_eq!(opened.code, 201, "{}", opened.body);
        assert_eq!(opened.body["reference_heartbeat_seconds"], 6);
        assert_eq!(opened.body["settings"]["tx_signaling_level_dbfs"], -24.0);
        assert_eq!(opened.body["sa818_devices"], json!([FIXTURE_SA818_DEVICE]));
        assert!(opened.body["sa818_channel"].is_null());
        let session = &opened.headers["location"];
        let first_etag = &opened.headers["etag"];
        assert_eq!(opened.body["_links"]["self"]["href"], *session);
        assert_eq!(
            send("GET", COLLECTION, None, None).body["interfaces"][0]["available"],
            false
        );
        assert_eq!(
            send("GET", session, None, None).headers["etag"],
            *first_etag
        );
        let in_use = json!({"interface_id":selector});
        assert_eq!(
            send("POST", COLLECTION, None, Some(in_use.clone())).code,
            409
        );
        assert_eq!(
            scenario
                .client
                .send_as_account(
                    "POST",
                    COLLECTION,
                    None,
                    Some(&in_use),
                    Some("different-console-session"),
                    Some(&browser),
                )
                .code,
            409
        );
        assert_eq!(
            send(
                "POST",
                session,
                Some(first_etag),
                Some(json!({"action":"save"}))
            )
            .code,
            422
        );
        assert_eq!(
            scenario
                .client
                .send_as_account(
                    "GET",
                    session,
                    None,
                    None,
                    Some("different-console-session"),
                    Some(&browser)
                )
                .code,
            404
        );

        let draft = json!({"action":"settings","settings":{"name":"Fixture Commissioned","callsign":"N0TEST/R",
            "mode":"repeater","multiport":true}});
        assert_eq!(send("POST", session, None, Some(draft.clone())).code, 428);
        assert_eq!(
            send("POST", session, Some("\"stale\""), Some(draft.clone())).code,
            412
        );
        assert_eq!(
            send(
                "POST",
                session,
                Some(&format!("W/{first_etag}")),
                Some(draft.clone())
            )
            .code,
            412
        );
        let mut staged = send("POST", session, Some(first_etag), Some(draft));
        assert_eq!(staged.code, 200, "{}", staged.body);
        assert_ne!(staged.headers["etag"], *first_etag);
        assert_eq!(staged.body["settings"]["name"], "Fixture Commissioned");
        staged = send(
            "POST",
            session,
            Some(&staged.headers["etag"]),
            Some(json!({"action":"measure","kind":"voice"})),
        );
        assert_eq!(staged.code, 200, "{}", staged.body);
        assert_eq!(staged.body["result"]["kind"], "voice");
        for (edit, expected) in [
            (json!({"tone_family":"ctcss"}), -24.5),
            (json!({"tone_family":"dcs"}), -24.0),
            (json!({"tone_family":"ctcss"}), -24.5),
            (json!({"tx_signaling_level_dbfs":-24.5}), -24.5),
            (json!({"tone_family":"dcs"}), -24.5),
            (json!({"tone_family":"none"}), -24.5),
        ] {
            staged = send(
                "POST",
                session,
                Some(&staged.headers["etag"]),
                Some(json!({"action":"settings","settings":edit})),
            );
            assert_eq!(staged.code, 200, "{}", staged.body);
            assert_eq!(staged.body["settings"]["tx_signaling_level_dbfs"], expected);
        }
        let mut program = json!({"action":"program_sa818","channel":{
            "device":FIXTURE_SA818_DEVICE,"rx_hz":446_100_000,"offset_hz":0,
            "bandwidth":"wide","squelch":4,"rx_tone":"0000","tx_tone":"0000"
        }});
        let staged_etag = &staged.headers["etag"];
        for (field, value) in [
            ("device", json!("/dev/ttyUSB42")),
            ("rx_hz", json!(200_000_000)),
        ] {
            let mut invalid = program.clone();
            invalid["channel"][field] = value;
            let rejected = send("POST", session, Some(staged_etag), Some(invalid));
            assert_eq!(rejected.code, 422, "{}", rejected.body);
        }
        let read = json!({"action":"read_sa818","device":FIXTURE_SA818_DEVICE});
        let use_readback = json!({"action":"use_sa818","device":FIXTURE_SA818_DEVICE});
        let unread = send(
            "POST",
            session,
            Some(staged_etag),
            Some(use_readback.clone()),
        );
        assert_eq!(unread.code, 409, "{}", unread.body);
        let other_uart = send(
            "POST",
            session,
            Some(staged_etag),
            Some(json!({"action":"read_sa818","device":"/dev/ttyUSB42"})),
        );
        assert_eq!(other_uart.code, 422, "{}", other_uart.body);
        runtime
            .commissioning_sa818_unavailable
            .store(true, Ordering::Release);
        let unsupported = send("POST", session, Some(staged_etag), Some(read.clone()));
        assert_eq!(unsupported.code, 200, "{}", unsupported.body);
        assert_eq!(unsupported.body["sa818_read_status"], "unavailable");
        assert!(unsupported.body["sa818_readback"].is_null());
        assert!(unsupported.body["sa818_channel"].is_null());
        runtime
            .commissioning_sa818_unavailable
            .store(false, Ordering::Release);
        let verified = send(
            "POST",
            session,
            Some(&unsupported.headers["etag"]),
            Some(read),
        );
        assert_eq!(verified.code, 200, "{}", verified.body);
        assert_eq!(verified.body["sa818_read_status"], "verified");
        assert_eq!(verified.body["sa818_readback"], program["channel"]);
        assert!(verified.body["sa818_channel"].is_null());
        let used = send(
            "POST",
            session,
            Some(&verified.headers["etag"]),
            Some(use_readback),
        );
        assert_eq!(used.code, 200, "{}", used.body);
        assert_eq!(used.body["sa818_channel"], verified.body["sa818_readback"]);
        let staged_etag = &used.headers["etag"];
        let mut programmed = send("POST", session, Some(staged_etag), Some(program.clone()));
        assert_eq!(programmed.code, 200, "{}", programmed.body);
        assert_eq!(programmed.body["sa818_channel"], program["channel"]);
        assert_eq!(programmed.body["sa818_program_uncertain"], false);
        assert!(programmed.body["sa818_readback"].is_null());
        assert_eq!(programmed.body["settings"]["deemphasis"], true);
        assert_eq!(programmed.body["settings"]["tx_preemphasis"], true);
        assert_ne!(programmed.headers["etag"], *staged_etag);
        for kind in ["noise", "squelch", "cos"] {
            programmed = send(
                "POST",
                session,
                Some(&programmed.headers["etag"]),
                Some(json!({"action":"measure", "kind":kind})),
            );
            assert_eq!(programmed.code, 200, "{}", programmed.body);
            assert_eq!(programmed.body["result"]["kind"], kind);
        }
        use commissioning_fixture::Measurement;
        assert_eq!(
            *runtime.commissioning_measurements.lock().unwrap(),
            [
                (Measurement::Voice, false),
                (Measurement::Noise, true),
                (Measurement::Squelch, true),
                (Measurement::Cos, false),
            ]
        );
        let keyed = send(
            "POST",
            session,
            Some(&programmed.headers["etag"]),
            Some(json!({"action":"test","signal":"reference"})),
        );
        assert_eq!(keyed.code, 200, "{}", keyed.body);
        assert_eq!(keyed.body["observations"]["ptt_requested"], true);
        assert_eq!(
            send(
                "POST",
                session,
                Some(&keyed.headers["etag"]),
                Some(json!({
                    "action":"read_sa818","device":FIXTURE_SA818_DEVICE,
                }))
            )
            .code,
            409
        );
        let while_keyed = send(
            "POST",
            session,
            Some(&keyed.headers["etag"]),
            Some(program.clone()),
        );
        assert_eq!(while_keyed.code, 409, "{}", while_keyed.body);
        let gain = send(
            "POST",
            session,
            Some(&keyed.headers["etag"]),
            Some(json!({"action":"settings","settings":{"tx_a_gain":320,"tx_b_gain":470}})),
        );
        assert_eq!(gain.code, 200, "{}", gain.body);
        assert_eq!(gain.body["observations"]["ptt_requested"], true);
        assert_eq!(gain.body["settings"]["tx_a_gain"], 320);
        assert_eq!(gain.body["settings"]["tx_b_gain"], 470);
        let renewed = send(
            "POST",
            session,
            Some(&gain.headers["etag"]),
            Some(json!({"action":"keepalive"})),
        );
        assert_eq!(renewed.code, 200, "{}", renewed.body);
        assert_eq!(renewed.headers["etag"], gain.headers["etag"]);
        assert_eq!(renewed.body["observations"]["ptt_requested"], true);
        let stopped = send(
            "POST",
            session,
            Some(&renewed.headers["etag"]),
            Some(json!({"action":"stop"})),
        );
        assert_eq!(stopped.code, 200, "{}", stopped.body);
        assert_eq!(stopped.body["observations"]["ptt_requested"], false);

        program["channel"]["offset_hz"] = json!(-5_000_000);
        runtime
            .commissioning_sa818_unavailable
            .store(true, Ordering::Release);
        let lost = send(
            "POST",
            session,
            Some(&stopped.headers["etag"]),
            Some(program.clone()),
        );
        assert_eq!(lost.code, 503, "{}", lost.body);
        let uncertain = send("GET", session, None, None);
        assert_eq!(uncertain.code, 200, "{}", uncertain.body);
        assert_eq!(uncertain.body["sa818_program_uncertain"], true);
        assert!(uncertain.body["sa818_channel"].is_null());
        let uncertain_etag = &uncertain.headers["etag"];
        for command in [
            json!({"action":"test","signal":"reference"}),
            json!({"action":"save"}),
        ] {
            let blocked = send("POST", session, Some(uncertain_etag), Some(command));
            assert_eq!(blocked.code, 409, "{}", blocked.body);
        }
        runtime
            .commissioning_sa818_unavailable
            .store(false, Ordering::Release);
        let retried = send("POST", session, Some(uncertain_etag), Some(program.clone()));
        assert_eq!(retried.code, 200, "{}", retried.body);
        assert_eq!(retried.body["sa818_channel"], program["channel"]);
        assert_eq!(retried.body["sa818_program_uncertain"], false);
        let simplex = send(
            "POST",
            session,
            Some(&retried.headers["etag"]),
            Some(json!({"action":"settings","settings":{"mode":"simplex"}})),
        );
        assert_eq!(simplex.code, 200, "{}", simplex.body);
        assert_eq!(simplex.body["sa818_channel"]["offset_hz"], -5_000_000);
        for command in [
            json!({"action":"test","signal":"reference"}),
            json!({"action":"save"}),
        ] {
            let blocked = send(
                "POST",
                session,
                Some(&simplex.headers["etag"]),
                Some(command),
            );
            assert_eq!(blocked.code, 409, "{}", blocked.body);
        }
        let split = send(
            "POST",
            session,
            Some(&simplex.headers["etag"]),
            Some(json!({"action":"read_sa818","device":FIXTURE_SA818_DEVICE})),
        );
        assert_eq!(split.code, 200, "{}", split.body);
        assert_eq!(split.body["sa818_readback"]["offset_hz"], -5_000_000);
        let split_etag = &split.headers["etag"];
        for command in [
            json!({"action":"use_sa818","device":FIXTURE_SA818_DEVICE}),
            program.clone(),
        ] {
            let rejected = send("POST", session, Some(split_etag), Some(command));
            assert_eq!(rejected.code, 422, "{}", rejected.body);
        }
        program["channel"]["offset_hz"] = json!(0);
        let corrected = send("POST", session, Some(split_etag), Some(program));
        assert_eq!(corrected.code, 200, "{}", corrected.body);
        assert_eq!(corrected.body["sa818_channel"]["offset_hz"], 0);
        let rekeyed = send(
            "POST",
            session,
            Some(&corrected.headers["etag"]),
            Some(json!({"action":"test","signal":"reference"})),
        );
        assert_eq!(rekeyed.code, 200, "{}", rekeyed.body);
        assert_eq!(rekeyed.body["observations"]["ptt_requested"], true);
        let stopped = send(
            "POST",
            session,
            Some(&rekeyed.headers["etag"]),
            Some(json!({"action":"stop"})),
        );
        assert_eq!(stopped.code, 200, "{}", stopped.body);
        assert_eq!(stopped.body["observations"]["ptt_requested"], false);
        assert_eq!(
            send("GET", PORTS, None, None).body["configuration"]["members"],
            json!([])
        );

        runtime.reject_credentials.store(true, Ordering::Release);
        let rejected_save = send(
            "POST",
            session,
            Some(&stopped.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(rejected_save.code, 409, "{}", rejected_save.body);
        assert!(runtime.commissioning.lock().unwrap().is_none());
        let retryable = send("GET", session, None, None);
        assert_eq!(retryable.body["save_state"], "idle");
        assert_eq!(retryable.body["settings"]["name"], "Fixture Commissioned");
        let released = send(
            "POST",
            session,
            Some(&retryable.headers["etag"]),
            Some(json!({"action":"keepalive"})),
        );
        assert_eq!(released.code, 200, "{}", released.body);
        assert_eq!(released.headers["etag"], retryable.headers["etag"]);
        assert!(runtime.commissioning.lock().unwrap().is_none());
        let resumed = send(
            "POST",
            session,
            Some(&released.headers["etag"]),
            Some(json!({"action":"test", "signal":"reference"})),
        );
        assert_eq!(resumed.code, 200, "{}", resumed.body);
        assert_eq!(resumed.body["observations"]["ptt_requested"], true);
        assert_eq!(
            send("GET", PORTS, None, None).body["configuration"]["members"],
            json!([])
        );

        let accepted = send(
            "POST",
            session,
            Some(&resumed.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(accepted.code, 201, "{}", accepted.body);
        assert!(runtime.commissioning.lock().unwrap().is_none());
        let id = accepted.body["created"].as_str().unwrap();
        let port = format!("{PORTS}{id}/");
        assert_eq!(accepted.headers["location"], port);
        assert_eq!(accepted.body["_links"]["self"]["href"], port);
        let readback = send("GET", session, None, None);
        assert_eq!(readback.code, 200, "{}", readback.body);
        assert_eq!(readback.body["save_state"], "saved");
        assert_eq!(readback.body["saved"], accepted.body);
        assert_eq!(
            send("GET", &port, None, None).body["configuration"]["callsign"],
            "N0TEST/R"
        );
        assert_eq!(
            send("GET", &format!("{port}interface/"), None, None).body["configuration"]["serial"]["device"],
            FIXTURE_SA818_DEVICE
        );
        assert_eq!(
            send(
                "POST",
                session,
                Some(&readback.headers["etag"]),
                Some(json!({"action":"save"}))
            )
            .code,
            409
        );
        assert_eq!(
            send("GET", PORTS, None, None).body["configuration"]["members"],
            json!([id])
        );
        assert_eq!(
            send("DELETE", session, Some(&readback.headers["etag"]), None).code,
            204
        );
        let saved = send("GET", &port, None, None);
        assert_eq!(
            saved.body["_links"]["rpt:commissioning"]["href"],
            COLLECTION
        );
        let start = json!({"existing_port":id});
        let reopen = send("POST", COLLECTION, None, Some(start.clone()));
        assert_eq!(reopen.code, 201, "{}", reopen.body);
        assert_eq!(reopen.body["settings"]["callsign"], "N0TEST/R");
        assert_eq!(reopen.body["settings"]["mode"], "simplex");
        let path = &reopen.headers["location"];
        assert_eq!(
            send("DELETE", path, Some(&reopen.headers["etag"]), None).code,
            204
        );
        assert_eq!(
            send("GET", &port, None, None).headers["etag"],
            saved.headers["etag"]
        );

        let reopen = send("POST", COLLECTION, None, Some(start));
        assert_eq!(reopen.code, 201, "{}", reopen.body);
        let path = &reopen.headers["location"];
        assert_eq!(
            send(
                "POST",
                path,
                Some(&reopen.headers["etag"]),
                Some(json!({
                    "action":"settings", "settings":{"multiport":false},
                }))
            )
            .code,
            403
        );
        let draft = send(
            "POST",
            path,
            Some(&reopen.headers["etag"]),
            Some(json!({
                "action":"settings", "settings":{"name":"Rechecked", "mode":"simplex_repeater",
                    "rx_tone_family":"dcs", "tx_tone_family":"ctcss"}
            })),
        );
        assert_eq!(draft.code, 200, "{}", draft.body);
        let updated = send(
            "POST",
            path,
            Some(&draft.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(updated.code, 201, "{}", updated.body);
        assert_eq!(updated.headers["location"], port);
        assert_eq!(
            send("GET", PORTS, None, None).body["configuration"]["members"],
            json!([id])
        );
        assert_eq!(
            send("GET", &port, None, None).body["configuration"]["name"],
            "Rechecked"
        );
        let radio = send("GET", &format!("{port}radio/"), None, None);
        assert_eq!(radio.body["configuration"]["duplex_mode"], "half");
        assert_eq!(
            radio.body["configuration"]["parrot"],
            json!({"enabled":true,"unlinked_only":true})
        );
        let rx = send("GET", &format!("{port}rx/signaling/"), None, None);
        let tx = send("GET", &format!("{port}tx/signaling/"), None, None);
        assert_eq!(rx.body["configuration"]["dcs"]["enabled"], true);
        assert_eq!(tx.body["configuration"]["ctcss"]["enabled"], true);

        let retry = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
        assert_eq!(retry.code, 201, "{}", retry.body);
        let retry_path = &retry.headers["location"];
        let staged = send(
            "POST",
            retry_path,
            Some(&retry.headers["etag"]),
            Some(json!({
                "action":"settings", "settings":{"name":"Unconfirmed commissioning save"},
            })),
        );
        assert_eq!(staged.code, 200, "{}", staged.body);
        let revision_before_save = runtime.observed().active_revision;
        let working = scenario.fixture.0.join("working/site/command/macros");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&working)
            .unwrap();
        let late = working.join("commissioning-late-edit.json");
        *runtime.late_working_edit.lock().unwrap() =
            Some((WorkingEditPoint::BeforeFinalInspection, late.clone()));
        let uncertain = send(
            "POST",
            retry_path,
            Some(&staged.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(
            uncertain.body["error"], "durability_unknown",
            "{}",
            uncertain.body
        );
        let status = send("GET", retry_path, None, None);
        assert_eq!(status.body["save_state"], "saved", "{}", status.body);
        assert_eq!(status.body["saved"]["created"], id);
        assert_eq!(status.body["saved"]["location"], port);
        assert_eq!(runtime.observed().active_revision, revision_before_save);
        assert!(late.exists());
        assert!(runtime.commissioning.lock().unwrap().is_none());
        assert_eq!(
            send(
                "POST",
                retry_path,
                Some(&status.headers["etag"]),
                Some(json!({"action":"save"}))
            )
            .code,
            409
        );
    });
}

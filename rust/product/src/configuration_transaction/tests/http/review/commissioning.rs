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

fn with_revision_drift(
    fixture: &Fixture,
    runtime: &RuntimeFixture,
    request: impl FnOnce() -> Reply,
) -> Reply {
    let files = WorkingFiles::open(&fixture.0).unwrap();
    let (original, advanced) = {
        let guard = files.try_edit().unwrap();
        let tx = Transaction::new(&guard, LIMITS);
        let selected = tx.inspect().unwrap();
        assert_eq!(selected.status, StartupStatus::Ready);
        let revision = rptadv_peer_support::working_files::transaction::new_identity()
            .unwrap()
            .to_string();
        // Keep the same verified objects and working baseline under a new desired revision.
        let mut manifest: Value =
            serde_json::from_slice(&selected.desired.manifest().encode()).unwrap();
        manifest["id"] = json!(&revision);
        manifest["revision"] = json!(&revision);
        let bytes = serde_json::to_vec(&manifest).unwrap();
        guard
            .install_immutable(
                &ImmutableTarget::manifest(&revision).unwrap(),
                &bytes,
                tx.artifact_limits(),
            )
            .unwrap();
        let mut advanced = selected.state.clone();
        advanced.desired = ManifestRef {
            manifest: revision.parse().unwrap(),
            revision: revision.parse().unwrap(),
            sha256: hash(&bytes),
        };
        advanced.activation = Activation::Pending;
        (selected.state, advanced)
    };
    *runtime.commissioning_revision_drift.lock().unwrap() =
        Some((fixture.0.clone(), advanced.clone()));
    let reply = request();
    let guard = files.try_edit().unwrap();
    let tx = Transaction::new(&guard, LIMITS);
    let selected = tx.inspect().unwrap();
    assert_eq!(selected.state.desired, advanced.desired);
    tx.switch(Some(selected.digest), &original, None, None)
        .unwrap();
    reply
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
        let media =
            scenario
                .client
                .send_raw_with_identity("POST", COLLECTION, None, None, true, |curl| {
                    curl.args([
                        "--header",
                        "Origin: https://console.local",
                        "--header",
                        "X-Rpt-Advanced-Oidc-Issuer: https://fixture.local/realms/test",
                        "--header",
                        "X-Rpt-Advanced-Oidc-Subject: console-commissioner",
                        "--header",
                        &format!("X-Rpt-Advanced-Linux-Username: {browser}"),
                        "--header",
                        "Content-Type: APPLICATION/HAL+JSON",
                        "--data-binary",
                        "{}",
                    ]);
                });
        assert_eq!(media.code, 415);
        let error: Value = serde_json::from_slice(&media.body).unwrap();
        assert_eq!(error["error"], "unsupported_media_type");
        let selector = inventory.body["interfaces"][0]["id"].as_str().unwrap();
        let unknown = "f49c24c3-6c52-4a6b-942f-a8bd4eb56c50";
        runtime
            .commissioning_enabled
            .store(false, Ordering::Release);
        let disabled = send("GET", COLLECTION, None, None);
        assert_eq!(disabled.code, 503, "{}", disabled.body);
        runtime.commissioning_enabled.store(true, Ordering::Release);
        runtime.saves_inhibited.store(true, Ordering::Release);
        assert_eq!(send("GET", COLLECTION, None, None).code, 409);
        runtime.saves_inhibited.store(false, Ordering::Release);
        runtime.commissioning_claimed.store(true, Ordering::Release);
        let unavailable = send(
            "POST",
            COLLECTION,
            None,
            Some(json!({"interface_id":selector})),
        );
        assert_eq!(unavailable.code, 409, "{}", unavailable.body);
        runtime
            .commissioning_claimed
            .store(false, Ordering::Release);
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

        runtime
            .commissioning_external_carrier
            .store(true, Ordering::Release);
        let hardware_carrier = send(
            "POST",
            COLLECTION,
            None,
            Some(json!({"interface_id":selector})),
        );
        assert_eq!(hardware_carrier.code, 201, "{}", hardware_carrier.body);
        assert_eq!(hardware_carrier.body["settings"]["cos_source"], "hardware");
        let hardware_path = &hardware_carrier.headers["location"];
        let read = send(
            "POST",
            hardware_path,
            Some(&hardware_carrier.headers["etag"]),
            Some(json!({"action":"read_sa818","device":FIXTURE_SA818_DEVICE})),
        );
        assert_eq!(read.body["sa818_read_status"], "verified");
        let used = send(
            "POST",
            hardware_path,
            Some(&read.headers["etag"]),
            Some(json!({"action":"use_sa818","device":FIXTURE_SA818_DEVICE})),
        );
        assert_eq!(used.code, 200, "{}", used.body);
        let measured = send(
            "POST",
            hardware_path,
            Some(&used.headers["etag"]),
            Some(json!({"action":"measure","kind":"noise"})),
        );
        assert_eq!(measured.code, 200, "{}", measured.body);
        assert_eq!(
            runtime
                .commissioning_measurements
                .lock()
                .unwrap()
                .drain(..)
                .collect::<Vec<_>>(),
            [(commissioning_fixture::Measurement::Noise, false)],
        );
        assert_eq!(
            send(
                "DELETE",
                hardware_path,
                Some(&measured.headers["etag"]),
                None
            )
            .code,
            204
        );
        runtime
            .commissioning_external_carrier
            .store(false, Ordering::Release);

        let opened = send(
            "POST",
            COLLECTION,
            None,
            Some(json!({"interface_id":selector})),
        );
        assert_eq!(opened.code, 201, "{}", opened.body);
        assert_eq!(opened.body["reference_heartbeat_seconds"], 6);
        assert_eq!(opened.body["settings"]["tx_signaling_level_dbfs"], -24.0);
        assert_eq!(
            opened.body["sa818_devices"],
            json!([FIXTURE_SA818_DEVICE, FIXTURE_OTHER_SA818_DEVICE])
        );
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
        let incomplete = send(
            "POST",
            session,
            Some(first_etag),
            Some(json!({"action":"settings","settings":{"name":"Radio draft"}})),
        );
        assert_eq!(incomplete.code, 200, "{}", incomplete.body);
        let no_callsign = send(
            "POST",
            session,
            Some(&incomplete.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(no_callsign.code, 422, "{}", no_callsign.body);
        let mut staged = send(
            "POST",
            session,
            Some(&incomplete.headers["etag"]),
            Some(draft),
        );
        assert_eq!(staged.code, 200, "{}", staged.body);
        assert_ne!(staged.headers["etag"], *first_etag);
        assert_eq!(staged.body["settings"]["name"], "Fixture Commissioned");
        runtime
            .inhibit_after_save_admission
            .store(true, Ordering::Release);
        let inhibited = send(
            "POST",
            session,
            Some(&staged.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(inhibited.code, 409, "{}", inhibited.body);
        assert!(runtime.saves_inhibited.swap(false, Ordering::AcqRel));
        assert!(runtime.commissioning.lock().unwrap().is_some());
        assert_eq!(
            send("GET", session, None, None).headers["etag"],
            staged.headers["etag"],
        );
        let unsupported = send(
            "POST",
            session,
            Some(&staged.headers["etag"]),
            Some(json!({"action":"settings","settings":{
                "rx_tone_family":"ctcss","rx_ctcss_source":"external"
            }})),
        );
        assert_eq!(unsupported.code, 422, "{}", unsupported.body);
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
        let wrong_device = send(
            "POST",
            session,
            Some(&unsupported.headers["etag"]),
            Some(json!({"action":"read_sa818","device":FIXTURE_OTHER_SA818_DEVICE})),
        );
        assert_eq!(wrong_device.code, 200, "{}", wrong_device.body);
        assert_eq!(wrong_device.body["sa818_read_status"], "unavailable");
        assert!(wrong_device.body["sa818_readback"].is_null());
        assert!(wrong_device.body["sa818_channel"].is_null());
        runtime
            .commissioning_sa818_offset_hz
            .store(i32::MAX, Ordering::Release);
        let invalid_readback = send(
            "POST",
            session,
            Some(&wrong_device.headers["etag"]),
            Some(read.clone()),
        );
        assert_eq!(invalid_readback.code, 200, "{}", invalid_readback.body);
        assert_eq!(invalid_readback.body["sa818_read_status"], "unavailable");
        runtime
            .commissioning_sa818_offset_hz
            .store(0, Ordering::Release);
        let verified = send(
            "POST",
            session,
            Some(&invalid_readback.headers["etag"]),
            Some(read),
        );
        assert_eq!(verified.code, 200, "{}", verified.body);
        assert_eq!(verified.body["sa818_read_status"], "verified");
        assert_eq!(verified.body["sa818_readback"], program["channel"]);
        assert!(verified.body["sa818_channel"].is_null());
        let different_uart = send(
            "POST",
            session,
            Some(&verified.headers["etag"]),
            Some(json!({"action":"use_sa818","device":FIXTURE_OTHER_SA818_DEVICE})),
        );
        assert_eq!(different_uart.code, 409, "{}", different_uart.body);
        let used = send(
            "POST",
            session,
            Some(&verified.headers["etag"]),
            Some(use_readback.clone()),
        );
        assert_eq!(used.code, 200, "{}", used.body);
        assert_eq!(used.body["sa818_channel"], verified.body["sa818_readback"]);
        let used_again = send(
            "POST",
            session,
            Some(&used.headers["etag"]),
            Some(use_readback.clone()),
        );
        assert_eq!(used_again.code, 200, "{}", used_again.body);
        runtime
            .commissioning_reject_settings
            .store(true, Ordering::Release);
        let interrupted = send(
            "POST",
            session,
            Some(&used_again.headers["etag"]),
            Some(program.clone()),
        );
        assert_eq!(interrupted.code, 503, "{}", interrupted.body);
        let interrupted = send("GET", session, None, None);
        assert_eq!(interrupted.body["sa818_program_uncertain"], true);
        assert!(interrupted.body["sa818_channel"].is_null());
        let staged_etag = &interrupted.headers["etag"];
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
        let late_readback = send(
            "POST",
            session,
            Some(uncertain_etag),
            Some(json!({"action":"read_sa818","device":FIXTURE_SA818_DEVICE})),
        );
        assert_eq!(late_readback.code, 200, "{}", late_readback.body);
        assert_eq!(late_readback.body["sa818_read_status"], "verified");
        let untrusted = send(
            "POST",
            session,
            Some(&late_readback.headers["etag"]),
            Some(use_readback),
        );
        assert_eq!(untrusted.code, 409, "{}", untrusted.body);
        let retried = send(
            "POST",
            session,
            Some(&late_readback.headers["etag"]),
            Some(program.clone()),
        );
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
        let corrected = send("POST", session, Some(split_etag), Some(program.clone()));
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
        let noise = send(
            "POST",
            session,
            Some(&stopped.headers["etag"]),
            Some(json!({"action":"measure","kind":"noise"})),
        );
        assert_eq!(noise.code, 200, "{}", noise.body);
        let desired_before = runtime.observed().active_revision;
        runtime
            .commissioning_sa818_retune_errors
            .lock()
            .unwrap()
            .extend([
                crate::management::Fault::Conflict,
                crate::management::Fault::Unavailable,
            ]);
        let failed = send(
            "POST",
            session,
            Some(&noise.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(failed.code, 409, "{}", failed.body);
        assert_eq!(runtime.observed().active_revision, desired_before);
        let commands = runtime
            .commissioning_sa818_retunes
            .lock()
            .unwrap()
            .drain(..)
            .map(|channel| channel.squelch)
            .collect::<Vec<_>>();
        assert_eq!(commands, [0, 4]);
        let uncertain = send("GET", session, None, None);
        assert_eq!(uncertain.body["sa818_program_uncertain"], true);
        assert_eq!(uncertain.body["save_state"], "idle");
        let resumed = send(
            "POST",
            session,
            Some(&uncertain.headers["etag"]),
            Some(json!({"action":"settings","settings":{"tx_a_gain":320}})),
        );
        assert_eq!(resumed.code, 200, "{}", resumed.body);
        let retuned = send(
            "POST",
            session,
            Some(&resumed.headers["etag"]),
            Some(program.clone()),
        );
        assert_eq!(retuned.code, 200, "{}", retuned.body);
        assert_eq!(retuned.body["sa818_program_uncertain"], false);
        let stopped = send(
            "POST",
            session,
            Some(&retuned.headers["etag"]),
            Some(json!({"action":"measure","kind":"noise"})),
        );
        assert_eq!(stopped.code, 200, "{}", stopped.body);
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
        for action in [
            json!({"action":"read_sa818","device":FIXTURE_SA818_DEVICE}),
            program.clone(),
        ] {
            let closed = send(
                "POST",
                session,
                Some(&retryable.headers["etag"]),
                Some(action),
            );
            assert_eq!(closed.code, 422, "{}", closed.body);
        }
        let released = send(
            "POST",
            session,
            Some(&retryable.headers["etag"]),
            Some(json!({"action":"keepalive"})),
        );
        assert_eq!(released.code, 200, "{}", released.body);
        assert_eq!(released.headers["etag"], retryable.headers["etag"]);
        assert!(runtime.commissioning.lock().unwrap().is_none());
        runtime.reject_credentials.store(true, Ordering::Release);
        let still_rejected = send(
            "POST",
            session,
            Some(&released.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(still_rejected.code, 409, "{}", still_rejected.body);
        let released = send("GET", session, None, None);
        assert_eq!(released.body["save_state"], "idle");
        assert!(runtime.commissioning.lock().unwrap().is_none());
        let stale = with_revision_drift(scenario.fixture, &runtime, || {
            send(
                "POST",
                session,
                Some(&released.headers["etag"]),
                Some(json!({"action":"measure","kind":"voice"})),
            )
        });
        assert_eq!(stale.code, 409, "{}", stale.body);
        assert_eq!(stale.body["error"], "conflict");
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

        let (prepare, wait) = mpsc::channel();
        *runtime.resume_preparation.lock().unwrap() = Some(wait);
        let accepted = thread::scope(|saves| {
            let save = saves.spawn(|| {
                send(
                    "POST",
                    session,
                    Some(&resumed.headers["etag"]),
                    Some(json!({"action":"save"})),
                )
            });
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let status = send("GET", session, None, None);
                assert_eq!(status.code, 200, "{}", status.body);
                if status.body["save_state"] == "pending" {
                    assert!(status.body["saved"].is_null());
                    break;
                }
                assert!(Instant::now() < deadline, "save never became pending");
                thread::sleep(Duration::from_millis(10));
            }
            prepare.send(()).unwrap();
            save.join().unwrap()
        });
        assert_eq!(accepted.code, 201, "{}", accepted.body);
        assert!(runtime.commissioning.lock().unwrap().is_none());
        let commands = runtime
            .commissioning_sa818_retunes
            .lock()
            .unwrap()
            .drain(..)
            .map(|channel| channel.squelch)
            .collect::<Vec<_>>();
        assert_eq!(commands, [0]);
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
        runtime
            .commissioning_reopen_radioless
            .store(true, Ordering::Release);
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
        runtime
            .commissioning_reopen_radioless
            .store(false, Ordering::Release);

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
        let selected_revision = || {
            let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
            let guard = files.try_edit().unwrap();
            let selected = Transaction::new(&guard, LIMITS).inspect().unwrap();
            (selected.state.desired.revision, selected.digest)
        };
        let before = selected_revision();
        runtime
            .commissioning_fail_stage_identity
            .store(true, Ordering::Release);
        let refused = send(
            "POST",
            path,
            Some(&draft.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(refused.code, 503, "{}", refused.body);
        assert_eq!(refused.body["error"], "storage_fault");
        assert_eq!(selected_revision(), before);
        assert!(runtime.commissioning.lock().unwrap().is_none());
        let retryable = send("GET", path, None, None);
        assert_eq!(retryable.code, 200, "{}", retryable.body);
        assert_eq!(retryable.body["save_state"], "idle");
        assert_eq!(retryable.headers["etag"], draft.headers["etag"]);
        let updated = send(
            "POST",
            path,
            Some(&retryable.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(updated.code, 201, "{}", updated.body);
        assert_ne!(
            updated.body["desired_revision"].as_str(),
            Some(before.0.as_str())
        );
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

        let stale = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
        assert_eq!(stale.code, 201, "{}", stale.body);
        let stale_path = &stale.headers["location"];
        let active = runtime.observed().active_revision.unwrap();
        let site = send("GET", SITE_PATH, None, None);
        let correct = prior_working(&scenario.fixture.0, SITE);
        runtime.rollback.store(true, Ordering::Release);
        let changed = send(
            "PATCH",
            SITE_PATH,
            Some(&site.headers["etag"]),
            Some(
                json!([{"op":"replace","path":"/configuration/name","value":"Changed during setup"}]),
            ),
        );
        assert_eq!(changed.code, 202, "{}", changed.body);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let status = scenario.client.get("/api/v1/health/").body["status"].clone();
            if status["desired_revision"] == changed.body["desired_revision"]
                && status["historical_activation"] == "failed"
            {
                assert_eq!(status["active_revision"], active);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "site change did not finish rollback"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let rejected = send(
            "POST",
            stale_path,
            Some(&stale.headers["etag"]),
            Some(json!({"action":"keepalive"})),
        );
        assert_eq!(rejected.code, 409, "{}", rejected.body);
        let stopped = send(
            "POST",
            stale_path,
            Some(&stale.headers["etag"]),
            Some(json!({"action":"stop"})),
        );
        assert_eq!(stopped.code, 200, "{}", stopped.body);
        assert_eq!(stopped.body["observations"]["ptt_requested"], false);
        assert_eq!(
            send("DELETE", stale_path, Some(&stopped.headers["etag"]), None).code,
            204
        );

        let operations = send("GET", "/api/v1/operations/", None, None);
        let boot = operations.body["boot_id"].as_str().unwrap();
        let request_id = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
        let desired = send("GET", "/api/v1/status/desired/", None, None);
        correct();
        let storage = send("GET", "/api/v1/status/storage/", None, None);
        let recovered = scenario.client.send_as_account(
            "PUT",
            &format!("/api/v1/operations/{boot}/{request_id}/"),
            Some(("If-None-Match", "*")),
            Some(&json!({"configuration":{
                "submitted":true, "action":{"action":"reload_configuration"},
                "desired_etag":desired.headers["etag"],
                "working_fingerprint":storage.body["working_fingerprint"],
            }})),
            Some("console-commissioner"),
            Some(&browser),
        );
        assert_eq!(
            recovered.body["receipt"]["state"], "completed",
            "{}",
            recovered.body
        );
        scenario.client.ready();

        let recent_save = send("GET", path, None, None);
        let mut receipts = vec![(path.clone(), recent_save.headers["etag"].clone())];
        for number in 1..16 {
            let deadline = Instant::now() + Duration::from_secs(3);
            let opened = loop {
                let attempt = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
                if attempt.code != 409 || Instant::now() >= deadline {
                    break attempt;
                }
                thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(opened.code, 201, "receipt {number}: {}", opened.body);
            let lease = &opened.headers["location"];
            let edited = send(
                "POST",
                lease,
                Some(&opened.headers["etag"]),
                Some(
                    json!({"action":"settings","settings":{"name":format!("Calibration {number}")}}),
                ),
            );
            assert_eq!(edited.code, 200, "{}", edited.body);
            let saved = send(
                "POST",
                lease,
                Some(&edited.headers["etag"]),
                Some(json!({"action":"save"})),
            );
            assert_eq!(saved.code, 201, "{}", saved.body);
            scenario.client.ready();
            let receipt = send("GET", lease, None, None);
            assert_eq!(receipt.body["save_state"], "saved");
            receipts.push((lease.clone(), receipt.headers["etag"].clone()));
        }
        let full = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
        assert_eq!(full.code, 409, "{}", full.body);
        assert!(runtime.commissioning.lock().unwrap().is_none());
        for (session, tag) in receipts {
            assert_eq!(send("DELETE", &session, Some(&tag), None).code, 204);
        }

        for multiport in [false, true] {
            let site = send("GET", SITE_PATH, None, None);
            let mode = send(
                "PATCH",
                SITE_PATH,
                Some(&site.headers["etag"]),
                Some(json!([{"op":"replace","path":"/configuration/multiport","value":multiport}])),
            );
            assert_eq!(mode.code, 202, "{}", mode.body);
            let revision = mode.body["desired_revision"].as_str().unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while runtime.observed().active_revision.as_deref() != Some(revision) {
                assert!(Instant::now() < deadline, "site mode was never adopted");
                thread::sleep(Duration::from_millis(10));
            }
            scenario.client.ready();
            assert_eq!(
                send("GET", SITE_PATH, None, None).body["configuration"]["multiport"],
                multiport,
            );
            let second = loop {
                let attempt = send(
                    "POST",
                    COLLECTION,
                    None,
                    Some(json!({"interface_id":FIXTURE_AUXILIARY_INTERFACE})),
                );
                if !multiport || attempt.code != 409 || Instant::now() >= deadline {
                    break attempt;
                }
                thread::sleep(Duration::from_millis(10));
            };
            if multiport {
                assert_eq!(second.code, 201, "{}", second.body);
                assert_eq!(second.body["interface"]["capabilities"]["cos"], false);
                assert_eq!(
                    second.body["interface"]["capabilities"]["dsp_squelch"],
                    false
                );
                assert_eq!(second.body["settings"]["cos_source"], "dsp");
                let lease = &second.headers["location"];
                assert_eq!(
                    send("DELETE", lease, Some(&second.headers["etag"]), None).code,
                    204
                );
            } else {
                assert_eq!(second.code, 409, "{}", second.body);
                assert!(runtime.commissioning.lock().unwrap().is_none());
            }
        }

        let outdated = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
        assert_eq!(outdated.code, 201, "{}", outdated.body);
        runtime
            .commissioning_close_refused
            .store(true, Ordering::Release);
        let site_now = send("GET", SITE_PATH, None, None);
        let newer = send(
            "PATCH",
            SITE_PATH,
            Some(&site_now.headers["etag"]),
            Some(
                json!([{"op":"replace","path":"/configuration/name","value":"Revised during calibration"}]),
            ),
        );
        assert_eq!(newer.code, 202, "{}", newer.body);
        scenario.client.ready();
        assert_eq!(
            runtime.observed().active_revision.as_deref(),
            newer.body["desired_revision"].as_str(),
        );
        let path = &outdated.headers["location"];
        let stale = send(
            "POST",
            path,
            Some(&outdated.headers["etag"]),
            Some(json!({"action":"keepalive"})),
        );
        assert_eq!(stale.code, 409, "{}", stale.body);
        assert_eq!(stale.body["error"], "conflict");
        let retained = send("GET", path, None, None);
        assert_eq!(retained.code, 200, "{}", retained.body);
        assert_eq!(retained.headers["etag"], outdated.headers["etag"]);
        assert_eq!(retained.body["settings"], outdated.body["settings"]);
        assert!(runtime.commissioning.lock().unwrap().is_some());
        let safe = send(
            "POST",
            path,
            Some(&outdated.headers["etag"]),
            Some(json!({"action":"stop"})),
        );
        assert_eq!(safe.code, 200, "{}", safe.body);
        assert!(runtime.commissioning.lock().unwrap().is_some());
        runtime
            .commissioning_close_refused
            .store(false, Ordering::Release);
        let retired = send(
            "POST",
            path,
            Some(&safe.headers["etag"]),
            Some(json!({"action":"keepalive"})),
        );
        assert_eq!(retired.code, 410, "{}", retired.body);
        assert!(runtime.commissioning.lock().unwrap().is_none());

        let uart_offset = runtime
            .commissioning_sa818_offset_hz
            .load(Ordering::Acquire);
        runtime
            .commissioning_sa818_offset_hz
            .store(-1_000_000, Ordering::Release);
        for (emphasis, command) in [
            (false, program.clone()),
            (true, program.clone()),
            (true, json!({"action":"save"})),
        ] {
            let draft = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
            assert_eq!(draft.code, 201, "{}", draft.body);
            let path = &draft.headers["location"];
            let staged = send(
                "POST",
                path,
                Some(&draft.headers["etag"]),
                Some(json!({"action":"settings","settings":{
                    "mode":"simplex","deemphasis":emphasis,"tx_preemphasis":emphasis
                }})),
            );
            assert_eq!(staged.code, 200, "{}", staged.body);
            assert_eq!(staged.body["settings"]["deemphasis"], emphasis);
            assert_eq!(staged.body["settings"]["tx_preemphasis"], emphasis);
            // Enabling emphasis requires a profile compile. An already matching
            // profile reaches the guarded check before programming. Save checks
            // the selected revision before releasing the hardware owner.
            let rejected = with_revision_drift(scenario.fixture, &runtime, || {
                send("POST", path, Some(&staged.headers["etag"]), Some(command))
            });
            assert_eq!(rejected.code, 409, "{}", rejected.body);
            assert_eq!(rejected.body["error"], "conflict");
            assert!(runtime.commissioning.lock().unwrap().is_some());
            assert_eq!(
                runtime
                    .commissioning_sa818_offset_hz
                    .load(Ordering::Acquire),
                -1_000_000
            );
            let unchanged = send("GET", path, None, None);
            assert_eq!(unchanged.code, 200, "{}", unchanged.body);
            assert_eq!(unchanged.headers["etag"], staged.headers["etag"]);
            assert_eq!(unchanged.body["settings"], staged.body["settings"]);
            assert_eq!(
                unchanged.body["sa818_channel"],
                staged.body["sa818_channel"]
            );
            assert_eq!(
                send("DELETE", path, Some(&unchanged.headers["etag"]), None).code,
                204
            );
        }
        runtime
            .commissioning_sa818_offset_hz
            .store(uart_offset, Ordering::Release);

        let storage = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
        assert_eq!(storage.code, 201, "{}", storage.body);
        let storage_path = &storage.headers["location"];
        runtime
            .commissioning_storage_unavailable
            .store(true, Ordering::Release);
        let refused = send(
            "POST",
            storage_path,
            Some(&storage.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(refused.code, 503, "{}", refused.body);
        let failed = send("GET", storage_path, None, None);
        assert_eq!(failed.body["save_state"], "uncertain");
        assert!(failed.body["saved"].is_null());
        assert_eq!(
            send("DELETE", storage_path, Some(&failed.headers["etag"]), None).code,
            204
        );

        let monitor_sa818 = |path: &str, etag: &str| {
            let read = send(
                "POST",
                path,
                Some(etag),
                Some(json!({"action":"read_sa818","device":FIXTURE_SA818_DEVICE})),
            );
            assert_eq!(read.code, 200, "{}", read.body);
            assert_eq!(read.body["sa818_read_status"], "verified");
            let used = send(
                "POST",
                path,
                Some(&read.headers["etag"]),
                Some(json!({"action":"use_sa818","device":FIXTURE_SA818_DEVICE})),
            );
            assert_eq!(used.code, 200, "{}", used.body);
            let noise = send(
                "POST",
                path,
                Some(&used.headers["etag"]),
                Some(json!({"action":"measure","kind":"noise"})),
            );
            assert_eq!(noise.code, 200, "{}", noise.body);
            assert_eq!(
                runtime.commissioning_measurements.lock().unwrap().last(),
                Some(&(commissioning_fixture::Measurement::Noise, true))
            );
            noise
        };

        let hardware = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
        assert_eq!(hardware.code, 201, "{}", hardware.body);
        assert_eq!(hardware.body["settings"]["cos_source"], "dsp");
        let hardware_path = &hardware.headers["location"];
        let noise = monitor_sa818(hardware_path, &hardware.headers["etag"]);
        let hardware = send(
            "POST",
            hardware_path,
            Some(&noise.headers["etag"]),
            Some(json!({"action":"settings","settings":{"cos_source":"hardware"}})),
        );
        assert_eq!(hardware.code, 200, "{}", hardware.body);
        // The fixture retains the observed monitoring baseline after the COS switch.
        assert!(
            runtime
                .commissioning
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(_, hardware, _)| hardware.sa818_restore.is_some())
        );
        let hardware_saved = send(
            "POST",
            hardware_path,
            Some(&hardware.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(hardware_saved.code, 201, "{}", hardware_saved.body);
        assert_eq!(hardware_saved.headers["location"], port);
        assert!(
            runtime
                .commissioning_sa818_retunes
                .lock()
                .unwrap()
                .is_empty()
        );
        scenario.client.ready();
        let rx = send("GET", &format!("{port}rx/signaling/"), None, None);
        assert_eq!(
            rx.body["configuration"]["squelch"]["source"],
            "radio_interface_gpio"
        );

        let retry = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
        assert_eq!(retry.code, 201, "{}", retry.body);
        let retry_path = &retry.headers["location"];
        let staged = send(
            "POST",
            retry_path,
            Some(&retry.headers["etag"]),
            Some(json!({
                "action":"settings", "settings":{
                    "name":"Unconfirmed commissioning save","cos_source":"dsp"
                },
            })),
        );
        assert_eq!(staged.code, 200, "{}", staged.body);
        let noise = monitor_sa818(retry_path, &staged.headers["etag"]);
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
            Some(&noise.headers["etag"]),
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
        assert_ne!(
            status.body["saved"]["desired_revision"].as_str(),
            revision_before_save.as_deref()
        );
        let retunes = runtime.commissioning_sa818_retunes.lock().unwrap();
        assert_eq!(retunes.len(), 1, "{retunes:?}");
        assert_eq!(retunes[0].device, FIXTURE_SA818_DEVICE);
        assert_eq!(retunes[0].squelch, 0);
        drop(retunes);
        assert_eq!(runtime.observed().active_revision, revision_before_save);
        assert!(late.exists());
        assert!(runtime.commissioning.lock().unwrap().is_none());
        assert_eq!(
            scenario.client.get("/api/v1/health/").body["status"]["storage"],
            "external_edit"
        );
        let disabled = send("GET", COLLECTION, None, None);
        assert_eq!(disabled.code, 409, "{}", disabled.body);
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

        fs::remove_file(&late).unwrap();
        let applied = operation(
            scenario.client,
            json!({
                "submitted":true,
                "action":{"action":"apply_configuration"},
                "desired_etag":scenario.client.etag(DESIRED),
            }),
        );
        assert_eq!(
            applied.body["receipt"]["state"], "completed",
            "{}",
            applied.body
        );
        scenario.client.ready();
        let expiring = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
        assert_eq!(expiring.code, 201, "{}", expiring.body);
        let now = Instant::now();
        app.fixture_expire_commissioning_at(now);
        assert!(runtime.commissioning.lock().unwrap().is_some());
        app.fixture_expire_commissioning_at(
            now + Duration::from_secs(crate::commissioning::LEASE_SECONDS),
        );
        assert!(runtime.commissioning.lock().unwrap().is_none());
        let expired = send("GET", &expiring.headers["location"], None, None);
        assert_eq!(expired.code, 410, "{}", expired.body);

        let live = send("POST", COLLECTION, None, Some(json!({"existing_port":id})));
        assert_eq!(live.code, 201, "{}", live.body);
        assert!(runtime.commissioning.lock().unwrap().is_some());
    });
    drop(app);
    assert!(runtime.commissioning.lock().unwrap().is_none());
}

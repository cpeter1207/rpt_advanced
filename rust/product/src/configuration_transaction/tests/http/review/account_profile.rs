//! Browser-authorized account editing uses the real guarded configuration and PIN store.
use super::*;
use crate::{
    management::access::{Access, AccessProvisioning},
    voice_storage::{Error as VoiceError, VoiceStore, decode_clip, encode_clip},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rpt_advanced_core::config::{
    resources::profiles::credentials::CredentialSlot, verify_mailbox_pin,
};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    os::unix::net::UnixListener,
};

pub(super) const OWNER: &str = "b9f08fb4-707c-4ae0-bd2f-6490ea38ace1";
const ROLE: &str = "b902bd11-8064-443a-89f7-ddbbc6d7d27f";
const SCOPED_ROLE: &str = "b902bd11-8064-443a-89f7-ddbbc6d7d280";
const GROUP: &str = "e81ebfe7-4608-4717-bdad-32a0bfd94f96";
const USERS: &str = "/api/v1/access/users/";
const USER: &str = "/api/v1/access/users/owner/";
const ROLES: &str = "/api/v1/access/roles/";
const GROUPS: &str = "/api/v1/access/role-groups/";
const API_KEYS: &str = "/api/v1/access/api-keys/";
const VOICE: &str = "/api/v1/voice-messaging/sessions/";
const ANNOUNCEMENTS: &str = "/api/v1/voice-messaging/announcements/";
const PIN: &str = "053247";
const NEW_PIN: &str = "067824";

pub(super) fn broker(listener: UnixListener, stop: &AtomicBool) {
    let mut revision = 0;
    let mut users = BTreeMap::from([(
        "owner".to_owned(),
        json!({
            "username":"owner","managed":false,"account_id":OWNER,
            "roles":[],"role_groups":[],"enabled":true,"effective_grants":[
                {"permission":"account_administration"},{"permission":"account_lifecycle"},
                {"permission":"web_console"},{"permission":"site_administration"},
                {"permission":"port_management"},{"permission":"port_configuration"},
                {"permission":"link_control"},{"permission":"announcement_management"},
                {"permission":"radio_dtmf"}
            ]
        }),
    )]);
    let mut policies = BTreeMap::new();
    while !stop.load(Ordering::Acquire) {
        let Ok((mut connection, _)) = listener.accept() else {
            thread::sleep(Duration::from_millis(1));
            continue;
        };
        let mut request = Vec::new();
        connection.read_to_end(&mut request).unwrap();
        let request: Value = serde_json::from_slice(&request).unwrap();
        let operation = request["op"].as_str().unwrap();
        let name = request["username"].as_str().unwrap_or("owner");
        let kind = request["kind"].as_str().unwrap_or("");
        let public = |mut row: Value, version: usize| {
            if row["roles"]
                .as_array()
                .is_some_and(|roles| roles.contains(&json!(ROLE)))
                && row["username"].is_string()
            {
                let grants = row["effective_grants"].as_array_mut().unwrap();
                if !grants
                    .iter()
                    .any(|grant| grant["permission"] == "web_console")
                {
                    grants.push(json!({"permission":"web_console"}));
                }
                grants.push(json!({"permission":"voice_messaging"}));
            }
            row["revision"] = json!(version.to_string());
            row
        };
        let reply = match operation {
            "get" | "authority" => {
                if operation == "authority" {
                    assert_eq!(request["id"], OWNER);
                }
                users.get(name).map_or_else(
                    || json!({"error":"missing"}),
                    |row| json!({"result":public(row.clone(), revision)}),
                )
            }
            "list" => {
                json!({"result":users.values().map(|row| public(row.clone(), revision)).collect::<Vec<_>>()})
            }
            "user-delete" => {
                assert_eq!(request["actor"], OWNER);
                assert_eq!(users.len(), 1);
                json!({"error":"last_account"})
            }
            "user-create" if users.contains_key(name) => json!({"error":"exists"}),
            "user-create" | "user-edit" => {
                assert_eq!(request["actor"], OWNER);
                let values = request["value"].as_object().unwrap();
                assert!(!values.contains_key("mailbox"));
                if request["validate_only"] == true {
                    json!({"result":{"valid":true}})
                } else {
                    if operation == "user-edit" {
                        assert_eq!(request["revision"], revision.to_string());
                    }
                    let row = users.entry(name.to_owned()).or_insert_with(|| {
                        json!({
                            "username":name, "managed":true, "account_id":request["account_id"],
                            "roles":[], "role_groups":[], "enabled":true, "effective_grants":[]
                        })
                    });
                    for (field, value) in values {
                        if field != "password" {
                            row[field] = value.clone();
                        }
                    }
                    revision += 1;
                    json!({"result":public(row.clone(), revision)})
                }
            }
            "policy-list" => {
                json!({"result":policies.get(kind).map(|row: &Value| public(row.clone(), revision)).into_iter().collect::<Vec<_>>()})
            }
            "policy-create" | "policy-edit" => {
                assert_eq!(request["actor"], OWNER);
                if operation == "policy-edit" {
                    assert_eq!(request["revision"], revision.to_string());
                }
                let mut row = request["value"].clone();
                row["id"] = json!(match kind {
                    "roles" => SCOPED_ROLE,
                    "role_groups" => GROUP,
                    _ => panic!("unexpected account policy kind"),
                });
                policies.insert(kind.to_owned(), row.clone());
                revision += 1;
                json!({"result":public(row, revision)})
            }
            "policy-get" => policies
                .get(kind)
                .filter(|row| row["id"] == request["id"])
                .map_or_else(
                    || json!({"error":"missing"}),
                    |row| json!({"result":public(row.clone(), revision)}),
                ),
            "policy-delete" => {
                assert_eq!(request["actor"], OWNER);
                assert_eq!(request["revision"], revision.to_string());
                assert_eq!(policies.remove(kind).unwrap()["id"], request["id"]);
                revision += 1;
                json!({"result":{}})
            }
            _ => panic!("unexpected account fixture operation"),
        };
        connection
            .write_all(&serde_json::to_vec(&reply).unwrap())
            .unwrap();
    }
}

fn role_collection(send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply, port: &str) {
    let initial = send("GET", ROLES, None, None);
    assert_eq!(initial.body["_embedded"]["items"], json!([]));
    let role =
        |name, port| json!({"name":name, "grants":[{"permission":"link_control","port":port}]});
    assert_eq!(
        send("POST", ROLES, None, Some(role("Unknown port", SCOPED_ROLE))).code,
        422
    );
    let created = send("POST", ROLES, None, Some(role("Radio operator", port)));
    assert_eq!(created.code, 201, "{}", created.body);
    let path = &created.headers["location"];
    let read = send("GET", path, None, None);
    assert_eq!(read.body["grants"][0]["port"], port);
    assert_eq!(read.headers["etag"], created.headers["etag"]);
    let listed = send("GET", ROLES, None, None);
    assert_eq!(
        listed.body["_embedded"]["items"][0]["etag"],
        read.headers["etag"]
    );
    assert_eq!(listed.body["_links"]["item"][0]["href"], path.as_str());
    let scoped = json!({"permission":"link_control","port":port});
    let global = json!({"permission":"web_console"});
    let replacement = json!({"name":"Link operator","grants":[scoped,global]});
    assert_eq!(send("PUT", path, None, Some(replacement.clone())).code, 428);
    let edited = send("PUT", path, Some(&read.headers["etag"]), Some(replacement));
    assert_eq!(edited.code, 200);
    assert_eq!(edited.body["name"], "Link operator");
    let retained = send("GET", path, None, None);
    assert_eq!(retained.code, 200);
    let grants = retained.body["grants"].as_array().unwrap();
    assert_eq!(grants.len(), 2);
    assert!(grants.contains(&scoped));
    assert!(grants.contains(&global));
    assert_eq!(
        send("DELETE", path, Some(&read.headers["etag"]), None).code,
        412
    );
    assert_eq!(
        send("DELETE", path, Some(&edited.headers["etag"]), None).code,
        204
    );
    assert_eq!(send("GET", path, None, None).code, 404);
}

fn credential(fixture: &Fixture, id: ResourceId, expected_pin: &str) -> Vec<u8> {
    let store = WorkingFiles::open(&fixture.0).unwrap();
    let guard = store.try_edit().unwrap();
    let selected = Transaction::new(&guard, LIMITS).inspect().unwrap();
    let credentials = selected.private.credentials().unwrap();
    let pin = credentials.get(id, CredentialSlot::Pin).unwrap();
    let bytes = pin.expose_bytes();
    assert!(verify_mailbox_pin(
        std::str::from_utf8(bytes).unwrap(),
        expected_pin
    ));
    bytes.to_vec()
}

fn recording(rate: u32) -> String {
    let bytes: Vec<_> = (0..rate / 10)
        .flat_map(|frame| {
            let phase = std::f64::consts::TAU * 440.0 * f64::from(frame) / f64::from(rate);
            ((phase.sin() * 8_000.0) as i16).to_le_bytes()
        })
        .collect();
    STANDARD.encode(bytes)
}

fn recorded_media(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    client: &Client<'_>,
    browser: &str,
    session: &str,
    voice_root: &Path,
) -> String {
    let mailbox = send("GET", session, None, None);
    let deposits = mailbox.body["_links"]["rpt:voice-deposits"]["href"]
        .as_str()
        .unwrap();
    assert_eq!(send("GET", deposits, None, None).code, 200);
    let deposit = json!({"number":"2743","pcm_s16le_8000":recording(8_000)});
    let mut invalid = deposit.clone();
    invalid["pcm_s16le_8000"] = json!("");
    assert_eq!(send("POST", deposits, None, Some(invalid)).code, 422);
    let mut missing = deposit.clone();
    missing["number"] = json!("9999");
    assert_eq!(send("POST", deposits, None, Some(missing)).code, 404);
    let mut long = deposit.clone();
    long["pcm_s16le_8000"] = json!(STANDARD.encode(vec![0; 2 * 8_001]));
    assert_eq!(send("POST", deposits, None, Some(long)).code, 422);
    assert_eq!(send("GET", VOICE, None, None).body["unread_count"], 0);
    assert_eq!(
        send("POST", deposits, None, Some(deposit.clone())).code,
        201
    );
    let full = send("POST", deposits, None, Some(deposit.clone()));
    assert_eq!(full.code, 507);
    assert_eq!(full.body["error"], "mailbox_full");
    assert_eq!(send("GET", VOICE, None, None).body["unread_count"], 1);

    let mailbox = send("GET", session, None, None);
    let [message] = mailbox.body["_embedded"]["items"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("expected one stored recording");
    };
    assert_eq!(message["unread"], true);
    assert_eq!(message["saved"], false);
    let member = message["_links"]["self"]["href"].as_str().unwrap();
    let audio = message["_links"]["rpt:voice-audio"]["href"]
        .as_str()
        .unwrap();
    let clip = client.send_raw_as_account(
        "GET",
        audio,
        None,
        None,
        Some("console-owner"),
        Some(browser),
    );
    assert_eq!(clip.code, 200);
    assert_eq!(clip.headers["content-type"], "audio/ogg");
    assert_eq!(clip.headers["cache-control"], "no-store");
    let decoded = decode_clip(&clip.body, 48_000).unwrap();
    assert!(decoded.samples.iter().any(|value| value.abs() > 0.1));

    let current = send("GET", member, None, None);
    let tag = &current.headers["etag"];
    let edit = json!([
        {"op":"test","path":"/unread","value":true},
        {"op":"replace","path":"/unread","value":false},
        {"op":"add","path":"/saved","value":true}
    ]);
    assert_eq!(send("PATCH", member, None, Some(edit.clone())).code, 428);
    let conflict = json!([{"op":"test","path":"/unread","value":false}]);
    assert_eq!(send("PATCH", member, Some(tag), Some(conflict)).code, 409);
    let saved = send("PATCH", member, Some(tag), Some(edit));
    assert_eq!(saved.code, 200);
    assert_eq!(saved.body["unread"], false);
    assert_eq!(saved.body["saved"], true);
    assert_eq!(send("GET", VOICE, None, None).body["unread_count"], 0);
    assert_eq!(send("DELETE", member, Some(tag), None).code, 412);
    let saved_tag = &saved.headers["etag"];
    let invalid = json!({"unread":true,"saved":true});
    assert_eq!(
        send("PUT", member, Some(saved_tag), Some(invalid)).code,
        422
    );
    let unchanged = json!({"unread":false,"saved":true});
    assert_eq!(
        send("PUT", member, Some(saved_tag), Some(unchanged)).code,
        200
    );
    assert_eq!(send("DELETE", member, Some(saved_tag), None).code, 204);
    assert_eq!(send("GET", member, None, None).code, 404);
    assert_eq!(send("GET", audio, None, None).code, 404);

    // A second, unplayed recording keeps its unread badge even after the owner saves it.
    assert_eq!(send("POST", deposits, None, Some(deposit)).code, 201);
    let inbox = send("GET", session, None, None);
    let message = &inbox.body["_embedded"]["items"][0];
    let member = message["_links"]["self"]["href"].as_str().unwrap();
    for (saved, expected) in [(false, 200), (true, 200), (false, 422)] {
        let current = send("GET", member, None, None);
        let body = json!({"unread":true,"saved":saved});
        let changed = send("PUT", member, Some(&current.headers["etag"]), Some(body));
        assert_eq!(changed.code, expected, "{}", changed.body);
        if expected == 200 {
            assert_eq!(changed.body["unread"], true);
            assert_eq!(changed.body["saved"], saved);
        }
    }
    assert_eq!(send("GET", VOICE, None, None).body["unread_count"], 1);
    let opened = send("POST", VOICE, None, Some(json!({})));
    assert_eq!(opened.code, 201);
    let fresh_session = opened.headers["location"].clone();
    assert_eq!(send("GET", session, None, None).code, 403);
    let reopened = send("GET", &fresh_session, None, None);
    assert_eq!(reopened.code, 200);
    let retained = &reopened.body["_embedded"]["items"][0];
    assert_eq!(retained["saved"], true);
    assert_eq!(retained["unread"], true);
    let next_member = retained["_links"]["self"]["href"].as_str().unwrap();
    assert_eq!(
        next_member.strip_prefix(fresh_session.as_str()).unwrap(),
        member.strip_prefix(session).unwrap()
    );
    let current = send("GET", next_member, None, None);
    assert_eq!(
        send("DELETE", next_member, Some(&current.headers["etag"]), None).code,
        204
    );
    assert_eq!(send("GET", VOICE, None, None).body["unread_count"], 0);

    assert_eq!(send("GET", ANNOUNCEMENTS, None, None).code, 200);
    let mut announcement = json!({"minutes":0,"pcm_s16le_48000":recording(48_000)});
    assert_eq!(
        send("POST", ANNOUNCEMENTS, None, Some(announcement.clone())).code,
        422
    );
    announcement["minutes"] = json!(15);
    let published = send("POST", ANNOUNCEMENTS, None, Some(announcement));
    assert_eq!(published.code, 201, "{}", published.body);
    let path = published.body["_links"]["rpt:announcement"]["href"]
        .as_str()
        .unwrap();
    let stored = client.get(path);
    assert_eq!(stored.code, 200);
    let config = &stored.body["configuration"];
    assert_eq!(config["timing"]["interval_ms"], 900_000);
    let file = Path::new(config["file"].as_str().unwrap());
    assert_eq!(file.parent(), Some(voice_root));
    let decoded = decode_clip(&fs::read(file).unwrap(), 48_000).unwrap();
    assert!(decoded.samples.iter().any(|value| value.abs() > 0.1));
    fresh_session
}

fn recorded_private_announcement(
    app: &Coordinator<RuntimeFixture>,
    runtime: &RuntimeFixture,
    client: &Client<'_>,
    port: ResourceId,
    voice_root: &Path,
    selector: &Path,
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
) {
    let publish = app.announcement_publisher();
    let owner = OWNER.parse().unwrap();
    let scope = ResourceScope::Port(port);
    let samples: Vec<_> = (0..800)
        .map(|sample| (std::f32::consts::TAU * 440.0 * sample as f32 / 8_000.0).sin() * 0.25)
        .collect();
    let clip = encode_clip(8_000, &samples).unwrap();
    let submit = |scope, member, minutes, data: &[u8]| {
        // The writer replies before releasing its busy flag.
        let expects_refusal = runtime.reject_credentials.load(Ordering::Acquire);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let result = publish(owner, scope, member, minutes, data.to_vec());
            if result != Err(VoiceError::Unavailable)
                || expects_refusal && !runtime.reject_credentials.load(Ordering::Acquire)
            {
                return result;
            }
            assert!(
                Instant::now() < deadline,
                "private announcement writer stayed unavailable"
            );
            thread::sleep(Duration::from_millis(4));
        }
    };

    let files = || {
        fs::read_dir(voice_root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<BTreeSet<_>>()
    };
    let before = files();
    assert_eq!(submit(scope, None, 0, &clip), Err(VoiceError::Invalid));
    assert_eq!(submit(scope, None, 7, &[]), Err(VoiceError::Invalid));
    let unknown_port = ResourceScope::Port(SITE.parse().unwrap());
    assert_eq!(
        submit(unknown_port, None, 7, &clip),
        Err(VoiceError::NotFound)
    );
    assert_eq!(files(), before);
    assert_eq!(submit(scope, None, 7, &clip), Ok(()));

    let collection = client.get(&format!("{PORTS}{port}/telemetry/announcements/"));
    assert_eq!(collection.code, 200);
    let [member] = collection.body["_links"]["item"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("expected one recorded announcement in the port scope");
    };
    let location = member["href"].as_str().unwrap();
    let stored = client.get(location);
    assert_eq!(stored.code, 200);
    let config = &stored.body["configuration"];
    assert_eq!(config["timing"]["interval_ms"], 420_000);
    let file = Path::new(config["file"].as_str().unwrap());
    assert_eq!(file.parent(), Some(voice_root));
    let stored_clip = fs::read(file).unwrap();
    assert_eq!(stored_clip, clip);
    let decoded = decode_clip(&stored_clip, 48_000).unwrap();
    assert!(decoded.samples.iter().any(|sample| sample.abs() > 0.1));

    let member_id = stored.body["id"].as_str().unwrap().parse().unwrap();
    let before = files();
    assert_eq!(submit(scope, Some(member_id), 9, &[]), Ok(()));
    let updated = client.get(location);
    assert_eq!(updated.code, 200);
    assert_eq!(updated.body["id"], stored.body["id"]);
    let mut expected = config.clone();
    expected["timing"]["interval_ms"] = json!(540_000);
    assert_eq!(updated.body["configuration"], expected);
    assert_eq!(fs::read(file).unwrap(), stored_clip);
    assert_eq!(files(), before);

    let selected = fs::read(selector).unwrap();
    let prepared = runtime.prepared_credentials.load(Ordering::Acquire);
    assert_eq!(
        submit(scope, Some(member_id), 11, &clip[..clip.len() - 1]),
        Err(VoiceError::Invalid)
    );
    assert_eq!(
        runtime.prepared_credentials.load(Ordering::Acquire),
        prepared
    );
    assert_eq!(fs::read(selector).unwrap(), selected);
    assert_eq!(files(), before);

    let replacement = encode_clip(8_000, &samples[..640]).unwrap();
    runtime.reject_credentials.store(true, Ordering::Release);
    assert_eq!(
        submit(scope, Some(member_id), 11, &replacement),
        Err(VoiceError::Unavailable)
    );
    assert_eq!(
        runtime.prepared_credentials.load(Ordering::Acquire),
        prepared + 1
    );
    assert!(!runtime.reject_credentials.load(Ordering::Acquire));
    let retained = client.get(location);
    assert_eq!(retained.code, 200);
    assert_eq!(retained.headers["etag"], updated.headers["etag"]);
    assert_eq!(retained.body["configuration"], expected);
    assert_eq!(fs::read(selector).unwrap(), selected);
    assert_eq!(fs::read(file).unwrap(), stored_clip);
    assert_eq!(files(), before);

    let edited = send(
        "POST",
        ANNOUNCEMENTS,
        None,
        Some(json!({
            "port":port.to_string(),"member":member_id.to_string(),
            "minutes":13,"pcm_s16le_8000":recording(8_000)
        })),
    );
    assert_eq!(edited.code, 201, "{}", edited.body);
    assert_eq!(edited.body["_links"]["rpt:announcement"]["href"], location);
    let replaced = client.get(location);
    assert_eq!(replaced.body["id"], stored.body["id"]);
    let config = &replaced.body["configuration"];
    assert_eq!(config["timing"]["interval_ms"], 780_000);
    let new_file = Path::new(config["file"].as_str().unwrap());
    assert_eq!(new_file.parent(), Some(voice_root));
    assert_ne!(new_file, file);
    let decoded = decode_clip(&fs::read(new_file).unwrap(), 48_000).unwrap();
    assert!(decoded.samples.iter().any(|sample| sample.abs() > 0.1));
    let after = client.get(&format!("{PORTS}{port}/telemetry/announcements/"));
    assert_eq!(
        after.body["_links"]["item"],
        collection.body["_links"]["item"]
    );
}

fn machine_credentials(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    client: &Client<'_>,
    operator: &str,
) {
    let label = json!({"name":"Field diagnostics"});
    assert_eq!(
        client
            .send_as_account(
                "POST",
                API_KEYS,
                None,
                Some(&label),
                Some("console-incoming"),
                Some(operator)
            )
            .code,
        403
    );
    let initial = send("GET", API_KEYS, None, None);
    assert_eq!(initial.body["_embedded"]["items"], json!([]));
    let invalid = json!({"name":"", "unrecognized":true});
    assert_eq!(send("POST", API_KEYS, None, Some(invalid)).code, 422);
    let created = send("POST", API_KEYS, None, Some(label));
    assert_eq!(created.code, 201, "API key creation");
    assert_eq!(created.headers["cache-control"], "no-store, no-transform");
    let path = &created.headers["location"];
    let token = created.body["token"].as_str().unwrap();
    assert!(token.starts_with("rptadv_"));
    let credential = format!("Bearer {token}");
    let authorize = |document| {
        client.send_raw_with_identity(
            "GET",
            document,
            Some(("Authorization", &credential)),
            None,
            true,
            |command| {
                command.args(["--header", "X-Rpt-Advanced-Oidc-Issuer: rptadv-machine-key"]);
            },
        )
    };
    let listed = send("GET", API_KEYS, None, None);
    let items = listed.body["_embedded"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "Field diagnostics");
    assert!(items[0].get("token").is_none());
    assert!(send("GET", path, None, None).body.get("token").is_none());
    assert_eq!(authorize("/api/v1/").code, 200);
    for restricted in [API_KEYS, VOICE] {
        assert_eq!(authorize(restricted).code, 403);
    }
    assert_eq!(send("DELETE", path, None, None).code, 204);
    assert_eq!(send("GET", path, None, None).code, 404);
    let revoked = authorize("/api/v1/");
    assert_eq!(revoked.code, 401);
    assert_eq!(revoked.headers["www-authenticate"], "Bearer");
}

fn browser_reload(client: &Client<'_>, browser: &str) {
    let send = |method, path, condition, body| {
        client.send_as_account(
            method,
            path,
            condition,
            body,
            Some("console-owner"),
            Some(browser),
        )
    };
    let configuration = send("GET", SITE_PATH, None, None).body["configuration"].clone();
    let desired = send("GET", DESIRED, None, None);
    assert_eq!(desired.code, 200);
    let working = send("GET", STORAGE, None, None);
    assert_eq!(working.code, 200);
    let operations = send("GET", "/api/v1/operations/", None, None);
    assert_eq!(operations.code, 200);
    let boot = operations.body["boot_id"].as_str().unwrap();
    let id = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
    let path = format!("/api/v1/operations/{boot}/{id}/");
    let request = json!({"configuration":{
        "submitted":true, "action":{"action":"reload_configuration"},
        "desired_etag":desired.headers["etag"],
        "working_fingerprint":working.body["working_fingerprint"]
    }});
    let submitted = send("PUT", &path, Some(("If-None-Match", "*")), Some(&request));
    assert_eq!(submitted.code, 200, "{}", submitted.body);
    assert_eq!(submitted.body["receipt"]["state"], "completed");
    let stored = send("GET", &path, None, None);
    assert_eq!(stored.code, 200);
    assert_eq!(stored.body["receipt"], submitted.body["receipt"]);
    client.ready();
    let selected = send("GET", DESIRED, None, None);
    assert_eq!(selected.code, 200);
    assert_ne!(selected.headers["etag"], desired.headers["etag"]);
    assert_eq!(
        send("GET", SITE_PATH, None, None).body["configuration"],
        configuration
    );
}

fn owned_mailbox_announcement_ports(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    client: &Client<'_>,
    id: ResourceId,
    port: &str,
) {
    let mailboxes = format!("{SITE_PATH}mailboxes/");
    let collection = send("GET", &mailboxes, None, None);
    assert_eq!(collection.code, 200, "{}", collection.body);
    let other = send(
        "POST",
        &mailboxes,
        Some(&collection.headers["etag"]),
        Some(json!({"key":"749","configuration":{
            "first_name":"Test","callsign":"N0TEST","pin":PIN
        }})),
    );
    assert_eq!(other.code, 201, "{}", other.body);
    client.ready();
    let other = &other.headers["location"];
    let owned = format!("{mailboxes}{id}/");
    let initial = send("GET", USER, None, None);
    assert_eq!(initial.code, 200);
    assert!(initial.body["mailbox"].get("announcement_ports").is_none());

    let reserved = send("GET", other, None, None);
    assert_eq!(reserved.code, 200);
    let conflict = send(
        "PATCH",
        USER,
        Some(&initial.headers["etag"]),
        Some(json!([{"op":"replace","path":"/mailbox/number","value":"749"}])),
    );
    assert_eq!(conflict.code, 409, "{}", conflict.body);
    let unchanged = send("GET", USER, None, None);
    assert_eq!(unchanged.headers["etag"], initial.headers["etag"]);
    assert_eq!(unchanged.body["mailbox"], initial.body["mailbox"]);
    assert_eq!(send("GET", other, None, None).body, reserved.body);

    let set_ports = |basis: &Reply, ports: Value| {
        send(
            "PATCH",
            USER,
            Some(&basis.headers["etag"]),
            Some(json!([{"op":"add","path":"/mailbox/announcement_ports","value":ports}])),
        )
    };

    let allowed = set_ports(&initial, json!([port]));
    assert_eq!(allowed.code, 200, "{}", allowed.body);
    client.ready();
    assert_eq!(allowed.body["mailbox"]["announcement_ports"], json!([port]));
    for ports in [json!([port, port]), json!([OWNER])] {
        let rejected = set_ports(&allowed, ports);
        assert_eq!(rejected.code, 422, "{}", rejected.body);
        let saved = send("GET", USER, None, None);
        assert_eq!(saved.headers["etag"], allowed.headers["etag"]);
        assert_eq!(saved.body["mailbox"], allowed.body["mailbox"]);
    }

    let empty = set_ports(&allowed, json!([]));
    assert_eq!(empty.code, 200, "{}", empty.body);
    client.ready();
    assert_eq!(empty.body["mailbox"]["announcement_ports"], json!([]));
    let unchanged = set_ports(&empty, json!([]));
    assert_eq!(unchanged.code, 200, "{}", unchanged.body);
    assert_eq!(unchanged.headers["etag"], empty.headers["etag"]);
    assert_eq!(unchanged.body["mailbox"], empty.body["mailbox"]);
    let saved = send("GET", &owned, None, None);
    assert_eq!(saved.code, 200, "{}", saved.body);
    assert_eq!(saved.body["configuration"]["announcement_ports"], json!([]));
    assert_eq!(saved.body["meta"]["credentials"]["pin_configured"], true);

    let removed = send(
        "PATCH",
        USER,
        Some(&empty.headers["etag"]),
        Some(json!([{"op":"replace","path":"/mailbox","value":null}])),
    );
    assert_eq!(removed.code, 200, "{}", removed.body);
    client.ready();
    let saved = send("GET", USER, None, None);
    assert_eq!(saved.code, 200);
    assert!(saved.body["mailbox"].is_null());
    for field in [
        "account_id",
        "enabled",
        "first_name",
        "roles",
        "role_groups",
    ] {
        assert_eq!(saved.body[field], initial.body[field], "{field}");
    }
    assert_eq!(send("GET", &owned, None, None).code, 404);
    let retained = send("GET", other, None, None);
    assert_eq!(retained.code, 200, "{}", retained.body);
    assert_eq!(retained.body["configuration"]["callsign"], "N0TEST");
}

pub(super) fn run(scenario: &mut Scenario<'_>) {
    let account_socket = scenario.fixture.0.join("acct.sock");
    let account_listener = UnixListener::bind(&account_socket).unwrap();
    account_listener.set_nonblocking(true).unwrap();
    let config: AccessProvisioning = serde_json::from_value(json!({
        "account_socket": account_socket,
        "issuer":"https://fixture.local/realms/test"
    }))
    .unwrap();
    let store = scenario.fixture.managed_store().unwrap();
    let voice_root = store.voice_root();
    let voice = VoiceStore::open(
        voice_root.clone(),
        crate::voice_storage::Limits {
            max_messages: 1,
            max_duration_seconds: 1,
            ..Default::default()
        },
    )
    .unwrap();
    let _cleanup = RemoveVoiceRoot(voice_root.clone());
    let runtime = Arc::new(RuntimeFixture::default());
    let app = Coordinator::for_service_with_access(
        store,
        KeyId::new("example").unwrap(),
        Arc::clone(&runtime),
        Arc::new(inputs()),
        None,
        Some(Arc::new(Access::new(config))),
        Some(Arc::new(voice)),
    )
    .unwrap();
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| broker(account_listener, &stop));
        scope.spawn(|| {
            while !stop.load(Ordering::Acquire) {
                if !app.poll_listener(scenario.listener, scenario.inbox) {
                    thread::sleep(Duration::from_millis(1));
                }
            }
        });
        let _stop = Stop(&stop);
        let browser = format!("owner+{OWNER}");
        let send = |method: &str, path: &str, match_tag: Option<&str>, body: Option<Value>| {
            scenario.client.send_as_account(
                method,
                path,
                match_tag.map(|tag| ("If-Match", tag)),
                body.as_ref(),
                Some("console-owner"),
                Some(&browser),
            )
        };
        let reject_html = |path: &str| {
            let response = scenario.client.send_as_account(
                "GET",
                path,
                Some(("Accept", "text/html")),
                None,
                Some("console-owner"),
                Some(&browser),
            );
            assert_eq!(response.code, 406, "{path}: {}", response.body);
            assert_eq!(response.body["error"], "not_acceptable");
        };
        let mailbox_id = || {
            let collection = scenario.client.get(&format!("{SITE_PATH}mailboxes/"));
            let link = collection.body["_links"]["item"][0]["href"]
                .as_str()
                .unwrap();
            link.trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap()
                .parse()
                .unwrap()
        };
        let check_secret = |reply: &Reply| {
            let json = reply.body.to_string();
            assert!(!json.contains(PIN) && !json.contains(NEW_PIN) && !json.contains("$argon2id$"));
            assert!(reply.body["mailbox"].get("pin").is_none());
        };

        let original = send("GET", USER, None, None);
        assert_eq!(original.code, 200);
        assert_eq!(original.body["managed"], false);
        reject_html(USER);
        let last = send("DELETE", USER, Some(&original.headers["etag"]), None);
        assert_eq!(last.code, 409);
        assert_eq!(last.body["error"], "last_account");
        let account = send(
            "PUT",
            USER,
            Some(&original.headers["etag"]),
            Some(json!({
                "first_name":"Chris", "roles":[ROLE], "role_groups":[GROUP],
                "mailbox":{"number":"2742","callsign":"N0TEST","pin":PIN}
            })),
        );
        assert_eq!(account.code, 200, "{}", account.body);
        assert_eq!(account.body["first_name"], "Chris");
        assert_eq!(account.body["roles"], json!([ROLE]));
        assert_eq!(account.body["role_groups"], json!([GROUP]));
        assert_eq!(account.body["mailbox"]["pin_configured"], true);
        check_secret(&account);
        let id = mailbox_id();
        let old_pin = credential(scenario.fixture, id, PIN);
        assert_eq!(
            scenario
                .client
                .send("POST", VOICE, None, Some(&json!({})))
                .code,
            403
        );
        let opened = send("POST", VOICE, None, Some(json!({})));
        assert_eq!(opened.code, 201, "{}", opened.body);
        let original_session = &opened.headers["location"];
        reject_html(original_session);
        assert_eq!(
            send("GET", original_session, None, None).body["number"],
            "2742"
        );
        assert_eq!(
            send("POST", VOICE, None, Some(json!({"number":"2743"}))).code,
            422
        );

        let renamed = send(
            "PATCH",
            USER,
            Some(&account.headers["etag"]),
            Some(json!([
                {"op":"replace","path":"/mailbox/number","value":"2743"},
                {"op":"replace","path":"/mailbox/callsign","value":"K1RAD"},
                {"op":"replace","path":"/roles","value":[]},
                {"op":"replace","path":"/role_groups","value":[]}
            ])),
        );
        assert_eq!(renamed.code, 200, "{}", renamed.body);
        assert_eq!(renamed.body["mailbox"]["number"], "2743");
        assert_eq!(renamed.body["mailbox"]["callsign"], "K1RAD");
        assert_eq!(renamed.body["roles"], json!([]));
        assert_eq!(renamed.body["role_groups"], json!([]));
        assert_eq!(mailbox_id(), id);
        assert!(credential(scenario.fixture, id, PIN) == old_pin);
        check_secret(&renamed);
        assert_eq!(send("GET", original_session, None, None).code, 403);

        let rekeyed = send(
            "PATCH",
            USER,
            Some(&renamed.headers["etag"]),
            Some(json!([
                {"op":"add","path":"/mailbox/pin","value":NEW_PIN},
                {"op":"replace","path":"/roles","value":[ROLE]},
                {"op":"remove","path":"/first_name"}
            ])),
        );
        assert_eq!(rekeyed.code, 200, "{}", rekeyed.body);
        assert_eq!(rekeyed.body["first_name"], "");
        assert_eq!(mailbox_id(), id);
        assert!(credential(scenario.fixture, id, NEW_PIN) != old_pin);
        check_secret(&rekeyed);
        assert_eq!(send("GET", original_session, None, None).code, 403);
        let reopened = send("POST", VOICE, None, Some(json!({})));
        assert_eq!(reopened.code, 201);
        let session = &reopened.headers["location"];
        assert_eq!(send("GET", session, None, None).body["number"], "2743");
        let session = &recorded_media(&send, scenario.client, &browser, session, &voice_root);

        let duplicate = send(
            "POST",
            USERS,
            None,
            Some(json!({
                "username":"owner","password":"fixture-password"
            })),
        );
        assert_eq!(duplicate.code, 409);
        assert_eq!(duplicate.body["error"], "account_exists");
        let added = send(
            "POST",
            USERS,
            None,
            Some(json!({
                "username":"incoming","first_name":"Riley","password":"fixture-password",
                "roles":[ROLE],"role_groups":[GROUP]
            })),
        );
        assert_eq!(added.code, 201, "{}", added.body);
        assert_eq!(added.body["roles"], json!([ROLE]));
        assert_eq!(added.body["role_groups"], json!([GROUP]));
        assert!(added.body.get("password").is_none());
        let other = format!("incoming+{}", added.body["account_id"].as_str().unwrap());
        let owner_root = send("GET", "/api/v1/", None, None);
        let get_as_incoming = |path: &str| {
            scenario.client.send_as_account(
                "GET",
                path,
                None,
                None,
                Some("console-incoming"),
                Some(&other),
            )
        };
        let incoming_root = get_as_incoming("/api/v1/");
        assert_eq!((owner_root.code, incoming_root.code), (200, 200));
        for username in [
            "incoming".to_owned(),
            format!("incoming+{OWNER}"),
            format!("retired+{}", added.body["account_id"].as_str().unwrap()),
        ] {
            let denied = scenario.client.send_as_account(
                "GET",
                "/api/v1/",
                None,
                None,
                Some("console-incoming"),
                Some(&username),
            );
            assert_eq!(denied.code, 403, "{username}");
            assert_eq!(denied.body["error"], "forbidden");
        }
        assert_eq!(
            owner_root.body["permissions"],
            json!({
                "account_lifecycle":true, "port_management":true,
                "system_administration":false, "issue_api_keys":true
            })
        );
        assert_eq!(
            incoming_root.body["permissions"],
            json!({
                "account_lifecycle":false, "port_management":false,
                "system_administration":false, "issue_api_keys":false
            })
        );
        for (relation, target) in [
            ("rpt:access-users", USERS),
            ("rpt:access-roles", ROLES),
            ("rpt:access-role-groups", GROUPS),
            ("rpt:api-keys", API_KEYS),
        ] {
            assert_eq!(owner_root.body["_links"][relation]["href"], target);
            assert!(incoming_root.body["_links"].get(relation).is_none());
        }
        assert_eq!(
            incoming_root.body["_links"]["rpt:status"]["href"],
            "/api/v1/status/"
        );
        let help = incoming_root.body["_links"]["help"]["href"]
            .as_str()
            .unwrap();
        let docs = get_as_incoming(help);
        assert_eq!(docs.code, 200);
        assert_eq!(docs.body["title"], "Repeater controller management");
        assert_eq!(
            docs.body["_links"]["describedby"]["href"],
            "/api/v1/openapi.json"
        );
        machine_credentials(&send, scenario.client, &other);
        assert_eq!(
            scenario
                .client
                .send_as_account(
                    "GET",
                    session,
                    None,
                    None,
                    Some("console-incoming"),
                    Some(&other)
                )
                .code,
            403
        );
        assert_eq!(send("DELETE", session, None, None).code, 204);
        assert_eq!(send("GET", session, None, None).code, 403);
        let listed = send("GET", USERS, None, None);
        assert_eq!(
            listed.body["_embedded"]["items"].as_array().unwrap().len(),
            2
        );
        let registered = port(scenario.client);
        let port_id = registered.trim_end_matches('/').rsplit('/').next().unwrap();
        recorded_private_announcement(
            &app,
            &runtime,
            scenario.client,
            port_id.parse().unwrap(),
            &voice_root,
            &scenario.fixture.0.join("state.json"),
            &send,
        );
        role_collection(&send, port_id);
        let created_group = send(
            "POST",
            GROUPS,
            None,
            Some(json!({
                "name":"Radio operators","roles":[ROLE],"users":[OWNER,added.body["account_id"]],
            })),
        );
        assert_eq!(created_group.code, 201, "{}", created_group.body);
        assert_eq!(
            created_group.body["users"],
            json!([OWNER, added.body["account_id"]])
        );
        let group_path = &created_group.headers["location"];
        let renamed = send(
            "PATCH",
            group_path,
            Some(&created_group.headers["etag"]),
            Some(json!([{"op":"replace","path":"/name","value":"Evening operators"}])),
        );
        assert_eq!(renamed.code, 200, "{}", renamed.body);
        let retained = send("GET", group_path, None, None);
        assert_eq!(retained.code, 200);
        assert_eq!(retained.body["name"], "Evening operators");
        assert_eq!(retained.body["roles"], created_group.body["roles"]);
        assert_eq!(retained.body["users"], created_group.body["users"]);
        let edited_group = send(
            "PATCH",
            group_path,
            Some(&retained.headers["etag"]),
            Some(json!([{"op":"remove","path":"/users"}])),
        );
        assert_eq!(edited_group.code, 200, "{}", edited_group.body);
        assert_eq!(edited_group.body["users"], json!([]));
        browser_reload(scenario.client, &browser);
        owned_mailbox_announcement_ports(&send, scenario.client, id, port_id);
    });
}

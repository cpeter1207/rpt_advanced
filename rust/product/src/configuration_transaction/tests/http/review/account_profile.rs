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
use rptadv_peer_support::https::AdmittedRequest;
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    sync::atomic::AtomicUsize,
};

pub(super) const OWNER: &str = "b9f08fb4-707c-4ae0-bd2f-6490ea38ace1";
const ROLE: &str = "b902bd11-8064-443a-89f7-ddbbc6d7d27f";
const DELEGATED_ROLE: &str = "c281892a-8053-54cb-9394-2d93e6acbbe0";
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
    broker_with_authority_change(listener, stop, None, None);
}

pub(super) fn broker_with_phone_suspension(
    listener: UnixListener,
    stop: &AtomicBool,
    suspend: &AtomicBool,
) {
    broker_with_authority_change(
        listener,
        stop,
        None,
        Some(AuthorityEvent::SuspendPhone(suspend)),
    );
}

type AuthorityReply = (UnixStream, Vec<u8>);

#[derive(Default)]
struct OperationAccountEvents {
    close_authority_connection: AtomicBool,
    hold_authority_reply: Mutex<Option<mpsc::Sender<AuthorityReply>>>,
    browser_lookups_before_suspension: AtomicUsize,
    advance_before_policy_write: AtomicBool,
    missing_operator: AtomicBool,
}

enum AuthorityEvent<'a> {
    Operations(&'a OperationAccountEvents),
    SuspendPhone(&'a AtomicBool),
}

fn broker_with_authority_change(
    listener: UnixListener,
    stop: &AtomicBool,
    queued_lookups: Option<&AtomicUsize>,
    event: Option<AuthorityEvent<'_>>,
) {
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
                {"permission":"radio_dtmf"},{"permission":"radio_listen"}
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
        if operation == "authority"
            && matches!(event, Some(AuthorityEvent::Operations(events)) if events.close_authority_connection.swap(false, Ordering::AcqRel))
        {
            // Model a broker connection ending after the request is read.
            continue;
        }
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
            if row["roles"]
                .as_array()
                .is_some_and(|roles| roles.contains(&json!(DELEGATED_ROLE)))
            {
                row["effective_grants"].as_array_mut().unwrap().extend([
                    json!({"permission":"account_administration"}),
                    json!({"permission":"site_administration"}),
                ]);
            }
            row["revision"] = json!(version.to_string());
            row
        };
        if matches!(operation, "policy-edit" | "policy-delete")
            && let Some(AuthorityEvent::Operations(events)) = event
            && events
                .advance_before_policy_write
                .swap(false, Ordering::AcqRel)
        {
            revision += 1;
        }
        let revision_text = revision.to_string();
        let reply = match operation {
            "get" if name == "broker-unavailable" => json!({"error":"unavailable"}),
            "get" if name == "queued-editor" && queued_lookups.is_some() => {
                let first = queued_lookups.unwrap().fetch_add(1, Ordering::Relaxed) == 0;
                let mut grants = vec![json!({"permission":"web_console"})];
                if first {
                    grants.push(json!({"permission":"site_administration"}));
                }
                json!({"result":{
                    "username":name, "managed":false,
                    "account_id":"44a51556-18de-4c47-8f42-2bb4d7c964c5",
                    "enabled":true, "effective_grants":grants
                }})
            }
            "get" | "authority" => {
                let user = if operation == "authority" {
                    users
                        .values()
                        .find(|row| row["account_id"] == request["id"] && row["enabled"] == true)
                } else {
                    users.get(name)
                };
                let reply = user.map_or_else(
                    || json!({"error":"missing"}),
                    |row| json!({"result":public(row.clone(), revision)}),
                );
                if operation == "authority"
                    && user.is_some_and(|row| row["username"] == "phone-caller")
                    && matches!(event, Some(AuthorityEvent::SuspendPhone(suspend)) if suspend.swap(false, Ordering::AcqRel))
                {
                    // Apply the external account change after this lookup captured its snapshot.
                    users.get_mut("phone-caller").unwrap()["enabled"] = json!(false);
                    revision += 1;
                }
                if let Some(AuthorityEvent::Operations(events)) = event {
                    const DEPARTING: &str = "departing";
                    if operation == "get"
                        && name == DEPARTING
                        && reply["result"]["enabled"] == true
                        && events.browser_lookups_before_suspension.fetch_update(
                            Ordering::AcqRel,
                            Ordering::Acquire,
                            |remaining| remaining.checked_sub(1),
                        ) == Ok(1)
                    {
                        // An external suspension lands after this browser lookup's snapshot.
                        users.get_mut(name).unwrap()["enabled"] = json!(false);
                        revision += 1;
                    } else if operation == "authority"
                        && reply["error"] == "missing"
                        && users
                            .get(DEPARTING)
                            .is_some_and(|row| row["account_id"] == request["id"])
                    {
                        events.missing_operator.store(true, Ordering::Release);
                    }
                }
                reply
            }
            "list" => {
                json!({"result":users.values().map(|row| public(row.clone(), revision)).collect::<Vec<_>>()})
            }
            "user-delete" => {
                assert_eq!(request["actor"], OWNER);
                assert_eq!(request["revision"], revision.to_string());
                if users.len() == 1 {
                    json!({"error":"last_account"})
                } else {
                    assert_eq!(users[name]["managed"], true);
                    users.remove(name).unwrap();
                    revision += 1;
                    json!({"result":{"deleted":true}})
                }
            }
            "user-create" if users.contains_key(name) => json!({"error":"exists"}),
            "user-create" | "user-edit" => {
                assert_eq!(request["actor"], OWNER);
                let values = request["value"].as_object().unwrap();
                assert!(!values.contains_key("mailbox"));
                if request["validate_only"] == true {
                    json!({"result":{"valid":true}})
                } else if operation == "user-edit"
                    && values.get("first_name") == Some(&json!("Broker refuses edit"))
                {
                    json!({"error":"unavailable"})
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
            "policy-edit" | "policy-delete" if request["revision"] != revision_text => {
                json!({"error":"stale"})
            }
            "policy-create" | "policy-edit" => {
                assert_eq!(request["actor"], OWNER);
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
                assert_eq!(policies.remove(kind).unwrap()["id"], request["id"]);
                revision += 1;
                json!({"result":{}})
            }
            _ => panic!("unexpected account fixture operation"),
        };
        let reply = serde_json::to_vec(&reply).unwrap();
        if operation == "authority"
            && let Some(AuthorityEvent::Operations(events)) = event
            && let Some(waiter) = events.hold_authority_reply.lock().unwrap().take()
        {
            // Keep accepting broker requests while the test holds this snapshot.
            waiter.send((connection, reply)).unwrap();
        } else {
            connection.write_all(&reply).unwrap();
        }
    }
}

fn role_collection(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    port: &str,
    events: &OperationAccountEvents,
) {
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
    let stale_write = |method, etag: &str, body| {
        events
            .advance_before_policy_write
            .store(true, Ordering::Release);
        let reply = send(method, path, Some(etag), body);
        assert_eq!(reply.code, 412, "{}", reply.body);
        assert_eq!(reply.body["error"], "precondition_failed");
        assert!(!events.advance_before_policy_write.load(Ordering::Acquire));
    };
    stale_write("PUT", &read.headers["etag"], Some(replacement.clone()));
    let current = send("GET", path, None, None);
    assert_eq!(current.body["name"], read.body["name"]);
    assert_eq!(current.body["grants"], read.body["grants"]);
    let edited = send(
        "PUT",
        path,
        Some(&current.headers["etag"]),
        Some(replacement),
    );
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
    stale_write("DELETE", &edited.headers["etag"], None);
    let current = send("GET", path, None, None);
    assert_eq!(current.body["grants"], retained.body["grants"]);
    assert_eq!(
        send("DELETE", path, Some(&current.headers["etag"]), None).code,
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
    runtime: &RuntimeFixture,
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
    let refused = send("PUT", deposits, None, Some(json!({})));
    assert_eq!(refused.code, 405, "{}", refused.body);
    assert_eq!(refused.body["error"], "method_not_allowed");
    assert_eq!(refused.headers["allow"], "GET, POST");
    assert_eq!(refused.body["_links"]["self"]["href"], deposits);

    let deposit_request = |media: Option<&str>| {
        client.send_raw_as_account(
            "POST",
            deposits,
            media.map(|value| ("Content-Type", value)),
            None,
            Some("console-owner"),
            Some(browser),
        )
    };
    let missing_media = deposit_request(None);
    assert_eq!(missing_media.code, 415);
    let empty = deposit_request(Some("APPLICATION/HAL+JSON"));
    assert_eq!(empty.code, 400);
    let malformed: Value = serde_json::from_slice(&empty.body).unwrap();
    assert_eq!(malformed["error"], "malformed");
    assert_eq!(
        send("GET", session, None, None).body["_embedded"]["items"],
        mailbox.body["_embedded"]["items"]
    );
    let deposit = json!({"number":"2743","pcm_s16le_8000":recording(8_000)});
    // The sender's session check can succeed just before the receiving revision goes away.
    runtime
        .voice_reads_until_unavailable
        .store(2, Ordering::Release);
    let retired = send("POST", deposits, None, Some(deposit.clone()));
    assert_eq!(retired.code, 503, "{}", retired.body);
    assert_eq!(retired.body["error"], "unavailable");
    assert_eq!(
        runtime
            .voice_reads_until_unavailable
            .load(Ordering::Acquire),
        0,
    );
    assert_eq!(send("GET", VOICE, None, None).body["unread_count"], 0);
    let mut invalid = deposit.clone();
    invalid["pcm_s16le_8000"] = json!("");
    assert_eq!(send("POST", deposits, None, Some(invalid)).code, 422);
    let mut interrupted = deposit.clone();
    let mut pcm = STANDARD
        .decode(deposit["pcm_s16le_8000"].as_str().unwrap())
        .unwrap();
    pcm.pop().unwrap();
    interrupted["pcm_s16le_8000"] = json!(STANDARD.encode(pcm));
    assert_eq!(send("POST", deposits, None, Some(interrupted)).code, 422);
    assert_eq!(
        send("GET", session, None, None).body["_embedded"]["items"],
        json!([])
    );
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
    // A selected site edit can precede runtime confirmation. The same browser session
    // must recover its existing message when both configuration revisions agree again.
    let previous_name = client.get(SITE_PATH).body["configuration"]["name"].clone();
    let rename = |name: Value| json!([{"op":"replace","path":"/configuration/name","value":name}]);
    let before = runtime.observed().active_revision.unwrap();
    let tag = send("GET", member, None, None).headers["etag"].clone();
    runtime.hold.store(true, Ordering::Release);
    let pending = client.edit(
        "PATCH",
        SITE_PATH,
        Some(&rename(json!("Mailbox adoption test"))),
    );
    let unread = send("GET", VOICE, None, None);
    let remove = send("DELETE", member, Some(&tag), None);
    let confirmed = runtime.confirm_pending();
    client.ready();
    assert_eq!(pending.code, 202, "{}", pending.body);
    assert_ne!(confirmed, before);
    assert_eq!(pending.body["desired_revision"], confirmed);
    for response in [unread, remove] {
        assert_eq!(response.code, 503, "{}", response.body);
        assert_eq!(response.body["error"], "unavailable");
    }
    assert_eq!(send("GET", VOICE, None, None).body["unread_count"], 1);
    assert_eq!(
        send("GET", session, None, None).body["_embedded"]["items"],
        mailbox.body["_embedded"]["items"]
    );
    let restored = client.edit("PATCH", SITE_PATH, Some(&rename(previous_name)));
    assert_eq!(restored.code, 202, "{}", restored.body);
    client.ready();

    let read_audio = || {
        client.send_raw_as_account(
            "GET",
            audio,
            None,
            None,
            Some("console-owner"),
            Some(browser),
        )
    };
    let id: ResourceId = member
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let file = voice_root.join(format!("{id}.opus"));
    let repair = file.with_extension("opus-recovery");
    let original = fs::read(&file).unwrap();
    fs::rename(&file, &repair).unwrap();
    let unavailable = read_audio();
    assert_eq!(unavailable.code, 503);
    let error: Value = serde_json::from_slice(&unavailable.body).unwrap();
    assert_eq!(error["error"], "storage_fault");
    let retained = send("GET", member, None, None);
    assert_eq!(retained.code, 200);
    assert_eq!(retained.headers["etag"], tag);
    assert_eq!(retained.body["unread"], true);
    assert_eq!(send("GET", VOICE, None, None).body["unread_count"], 1);
    fs::rename(&repair, &file).unwrap();
    let clip = read_audio();
    assert_eq!(clip.code, 200);
    assert_eq!(clip.body, original);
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
    // A refused second operation cannot consume the first unread message.
    for unsupported in [
        json!({"op":"test","path":"/duration_ms","value":current.body["duration_ms"]}),
        json!({"op":"remove","path":"/saved"}),
    ] {
        let patch = json!([{"op":"replace","path":"/unread","value":false}, unsupported]);
        assert_eq!(send("PATCH", member, Some(tag), Some(patch)).code, 422);
        let retained = send("GET", member, None, None);
        assert_eq!(retained.headers["etag"], *tag);
        assert_eq!(retained.body, current.body);
        assert_eq!(send("GET", VOICE, None, None).body["unread_count"], 1);
    }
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
    send: &(impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply + Sync),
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
    let prior_selection = fs::read(selector).unwrap();
    assert_eq!(
        app.fixture_record_announcement_with_existing_id(owner, port, clip.clone()),
        Err(Fault::Conflict)
    );
    assert_eq!(fs::read(selector).unwrap(), prior_selection);
    assert_eq!(files(), before);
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
    for (scope, wrong_member) in [
        (scope, port),
        (ResourceScope::Site(SITE.parse().unwrap()), member_id),
    ] {
        assert_eq!(
            submit(scope, Some(wrong_member), 11, &clip),
            Err(VoiceError::NotFound)
        );
    }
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
    for (index, data) in [replacement.as_slice(), &[]].into_iter().enumerate() {
        runtime.reject_credentials.store(true, Ordering::Release);
        assert_eq!(
            submit(scope, Some(member_id), 11, data),
            Err(VoiceError::Unavailable)
        );
        assert_eq!(
            runtime.prepared_credentials.load(Ordering::Acquire),
            prepared + index + 1
        );
        assert!(!runtime.reject_credentials.load(Ordering::Acquire));
        assert_eq!(files(), before);
    }
    let retained = client.get(location);
    assert_eq!(retained.code, 200);
    assert_eq!(retained.headers["etag"], updated.headers["etag"]);
    assert_eq!(retained.body["configuration"], expected);
    assert_eq!(fs::read(selector).unwrap(), selected);
    assert_eq!(fs::read(file).unwrap(), stored_clip);
    assert_eq!(files(), before);

    // The writer has synchronized the new clip before it prepares the revision.
    // A temporary working-store failure must leave that clip for safe reclamation.
    let working = selector.with_file_name("working");
    let parked = selector.with_file_name("test-parked-announcement-working");
    let (resume, pause) = mpsc::channel();
    *runtime.resume_preparation.lock().unwrap() = Some(pause);
    let failed = thread::scope(|threads| {
        let publication = threads.spawn(|| submit(scope, Some(member_id), 12, &replacement));
        let until = Instant::now() + Duration::from_secs(3);
        while runtime.resume_preparation.lock().unwrap().is_some() {
            assert!(
                Instant::now() < until,
                "publication did not reach preparation"
            );
            thread::sleep(Duration::from_millis(2));
        }
        fs::rename(&working, &parked).unwrap();
        resume.send(()).unwrap();
        let outcome = publication.join();
        fs::rename(&parked, &working).unwrap();
        outcome.unwrap()
    });
    assert_eq!(failed, Err(VoiceError::Storage));
    assert_eq!(fs::read(selector).unwrap(), selected);
    assert_eq!(client.get(location).body, updated.body);
    assert_eq!(fs::read(file).unwrap(), stored_clip);
    let new_files = files();
    let mut retained = new_files.difference(&before);
    let orphan = voice_root.join(retained.next().expect("retained recording"));
    assert!(retained.next().is_none());
    assert_eq!(fs::read(&orphan).unwrap(), replacement);

    let replacement = json!({
        "port":port.to_string(),"member":member_id.to_string(),
        "minutes":13,"pcm_s16le_8000":recording(8_000)
    });
    let edited = thread::scope(|scope| {
        runtime.hold.store(true, Ordering::Release);
        let publication = scope.spawn(|| send("POST", ANNOUNCEMENTS, None, Some(replacement)));
        let until = Instant::now() + Duration::from_secs(5);
        while runtime.terminal.lock().unwrap().is_none() {
            assert!(
                Instant::now() < until,
                "announcement did not reach adoption"
            );
            thread::sleep(Duration::from_millis(2));
        }

        // The publication occupies the voice worker until adoption is confirmed.
        let (finished, reads) = mpsc::channel();
        for _ in 0..3 {
            let finished = finished.clone();
            scope.spawn(move || {
                let reply = send("GET", ANNOUNCEMENTS, None, None);
                finished.send(reply).unwrap();
            });
        }
        drop(finished);
        let first = reads.recv_timeout(Duration::from_secs(5));
        runtime.confirm_pending();
        let refused = first.expect("full voice queue did not answer");
        assert_eq!(refused.code, 503, "{}", refused.body);
        assert_eq!(refused.body["error"], "unavailable");
        for _ in 0..2 {
            let queued = reads.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(queued.code, 200, "{}", queued.body);
            assert_eq!(queued.body["_links"]["self"]["href"], ANNOUNCEMENTS);
        }
        publication.join().unwrap()
    });
    assert_eq!(edited.code, 201, "{}", edited.body);
    assert_eq!(edited.body["_links"]["rpt:announcement"]["href"], location);
    assert!(
        !orphan.exists(),
        "the later confirmed revision reclaims the orphan"
    );
    let replaced = client.get(location);
    assert_eq!(replaced.body["id"], stored.body["id"]);
    let config = &replaced.body["configuration"];
    assert_eq!(config["timing"]["interval_ms"], 780_000);
    let new_file = Path::new(config["file"].as_str().unwrap());
    assert_eq!(new_file.parent(), Some(voice_root));
    assert_ne!(new_file, file);
    let decoded = decode_clip(&fs::read(new_file).unwrap(), 48_000).unwrap();
    assert!(decoded.samples.iter().any(|sample| sample.abs() > 0.1));
    let active = runtime.observed().active_revision.unwrap();
    let current_clip = fs::read(new_file).unwrap();
    let correct = prior_working(selector.parent().unwrap(), &member_id.to_string());
    runtime.rollback.store(true, Ordering::Release);
    let rolled_back = send(
        "POST",
        ANNOUNCEMENTS,
        None,
        Some(json!({
            "port":port.to_string(),"member":member_id.to_string(),
            "minutes":17,"pcm_s16le_48000":recording(48_000)
        })),
    );
    assert_eq!(rolled_back.code, 503, "{}", rolled_back.body);
    let health = client.get("/api/v1/health/").body["status"].clone();
    assert_eq!(health["historical_activation"], "failed");
    assert_eq!(health["active_revision"], active);
    assert_eq!(health["last_known_good"], active);
    assert_ne!(health["desired_revision"], active);
    let pending = client.get(location);
    assert_eq!(pending.code, 200);
    let desired = &pending.body["configuration"];
    assert_eq!(desired["timing"]["interval_ms"], 1_020_000);
    let proposed_file = Path::new(desired["file"].as_str().unwrap());
    assert_ne!(proposed_file, new_file);
    let proposed = decode_clip(&fs::read(proposed_file).unwrap(), 48_000).unwrap();
    assert!(proposed.samples.iter().any(|value| value.abs() > 0.1));
    assert_eq!(fs::read(new_file).unwrap(), current_clip);

    correct();
    let restored = reload_working(client);
    assert_eq!(
        restored.body["receipt"]["state"], "completed",
        "{}",
        restored.body
    );
    client.ready();
    assert_eq!(client.get(location).body["configuration"], *config);
    assert_eq!(fs::read(new_file).unwrap(), current_clip);
    let after = client.get(&format!("{PORTS}{port}/telemetry/announcements/"));
    assert_eq!(
        after.body["_links"]["item"],
        collection.body["_links"]["item"]
    );
}

fn deliver_browser_request_directly(
    client: &Client<'_>,
    send: impl FnOnce(&Client<'_>) -> Reply + Send,
    deliver: impl FnOnce(AdmittedRequest),
) -> Reply {
    let (listener, mut inbox) = start_review_listener(client.pki);
    let boundary = Client {
        pki: client.pki,
        port: listener.local_addr().port(),
        proxy: None,
    };
    thread::scope(|scope| {
        let response = scope.spawn(|| send(&boundary));
        let deadline = Instant::now() + Duration::from_secs(5);
        let admitted = loop {
            if let Some(request) = inbox.try_recv() {
                break request;
            }
            assert!(
                Instant::now() < deadline,
                "boundary request was not admitted"
            );
            thread::sleep(Duration::from_millis(1));
        };
        deliver(admitted);
        response.join().unwrap()
    })
}

fn access_handler_rejections(
    app: &Coordinator<RuntimeFixture>,
    client: &Client<'_>,
    browser: &str,
) {
    for (method, path, body, status, error) in [
        ("GET", "/api/v1/health/", None, 404, "not_found"),
        ("PUT", API_KEYS, Some(json!({})), 405, "method_not_allowed"),
    ] {
        let reply = deliver_browser_request_directly(
            client,
            |boundary| {
                boundary.send_as_account(
                    method,
                    path,
                    None,
                    body.as_ref(),
                    Some("console-owner"),
                    Some(browser),
                )
            },
            |request| app.fixture_deliver_to_access_handler(request),
        );
        assert_eq!(
            (reply.code, reply.body["error"].as_str()),
            (status, Some(error))
        );
    }
}

fn graph_and_voicemail_handler_rejections(
    app: &Coordinator<RuntimeFixture>,
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    client: &Client<'_>,
    browser: &str,
    session: &str,
) {
    let desired = send("GET", DESIRED, None, None);
    let inbox = send("GET", session, None, None);
    assert_eq!(desired.code, 200);
    assert_eq!(inbox.code, 200);
    // Only the foreign route shape matters. The voicemail handler still verifies the real session.
    let port_id = crate::fixture::station::LOCAL;
    let session_id = session.trim_end_matches('/').rsplit('/').next().unwrap();
    let operations = send("GET", "/api/v1/operations/", None, None);
    let boot = operations.body["boot_id"].as_str().unwrap();
    let foreign = format!("/api/v1/webrtc/ports/{port_id}/sessions/{boot}/{session_id}/");
    let tag = desired.headers["etag"].as_str();
    for (path, condition) in [(DESIRED, Some(("If-Match", tag))), (foreign.as_str(), None)] {
        let reply = deliver_browser_request_directly(
            client,
            |boundary| {
                boundary.send_as_account(
                    "GET",
                    path,
                    condition,
                    None,
                    Some("console-owner"),
                    Some(browser),
                )
            },
            |request| app.fixture_deliver_to_wrong_worker(request),
        );
        assert_eq!(
            (reply.code, reply.body["error"].as_str()),
            (405, Some("method_not_allowed"))
        );
    }
    assert_eq!(send("GET", DESIRED, None, None).headers["etag"], tag);
    assert_eq!(send("GET", session, None, None).body, inbox.body);
}

fn machine_credentials(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    client: &Client<'_>,
    operator: &str,
    port: &str,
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
    assert_eq!(authorize("/api/v1/status/snapshot/?site=true").code, 200);
    let webrtc = format!("/api/v1/webrtc/ports/{port}/sessions/");
    assert_eq!(send("GET", &webrtc, None, None).code, 200);
    for restricted in [API_KEYS, VOICE, &webrtc, "/api/v1/commissioning/"] {
        assert_eq!(authorize(restricted).code, 403);
    }
    let stream = client.send_raw_with_identity(
        "GET",
        "/api/v1/status/stream/?site=true",
        Some(("Authorization", &credential)),
        None,
        true,
        |command| {
            for header in [
                "X-Rpt-Advanced-Oidc-Issuer: rptadv-machine-key",
                "Origin: https://console.local",
                "Connection: Upgrade",
                "Upgrade: websocket",
                "Sec-WebSocket-Version: 13",
                "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
                "Sec-WebSocket-Protocol: rptadv.status.v1",
            ] {
                command.args(["--header", header]);
            }
        },
    );
    assert_eq!(stream.code, 403);
    assert_eq!(
        serde_json::from_slice::<Value>(&stream.body).unwrap()["error"],
        "forbidden",
    );
    assert_eq!(send("DELETE", path, None, None).code, 204);
    assert_eq!(send("GET", path, None, None).code, 404);
    let revoked = authorize("/api/v1/");
    assert_eq!(revoked.code, 401);
    assert_eq!(revoked.headers["www-authenticate"], "Bearer");
}

fn browser_reload(
    app: &Coordinator<RuntimeFixture>,
    client: &Client<'_>,
    fixture: &Fixture,
    browser: &str,
    events: &OperationAccountEvents,
) {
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
        "submitted":false, "action":{"action":"reload_configuration"},
        "desired_etag":desired.headers["etag"],
        "working_fingerprint":working.body["working_fingerprint"]
    }});
    let drafted = send("PUT", &path, Some(("If-None-Match", "*")), Some(&request));
    assert_eq!(drafted.code, 200, "{}", drafted.body);
    let draft = send("GET", &path, None, None);
    assert_eq!(draft.code, 200);
    assert_eq!(draft.body["receipt"]["state"], "draft");
    let submit = json!([{"op":"replace","path":"/configuration/submitted","value":true}]);
    let submit_draft = || {
        send(
            "PATCH",
            &path,
            Some(("If-Match", &draft.headers["etag"])),
            Some(&submit),
        )
    };

    events
        .close_authority_connection
        .store(true, Ordering::Release);
    let failed = submit_draft();
    assert_eq!(failed.code, 503, "{}", failed.body);
    assert_eq!(failed.body["error"], "unavailable");
    assert!(!events.close_authority_connection.load(Ordering::Acquire));
    let pending = send("GET", &path, None, None);
    assert_eq!(pending.body, draft.body);
    assert_eq!(pending.headers["etag"], draft.headers["etag"]);
    assert_eq!(
        send("GET", DESIRED, None, None).headers["etag"],
        desired.headers["etag"]
    );

    let selector = fixture.0.join("state.json");
    let receipts = fixture.0.join("operations.json");
    let before = fs::read(&selector).unwrap();
    let durable_draft = fs::read(&receipts).unwrap();
    let (hold, held) = mpsc::channel();
    *events.hold_authority_reply.lock().unwrap() = Some(hold);
    let (stale, role) = thread::scope(|scope| {
        let pending = scope.spawn(submit_draft);
        let (mut authority, snapshot) = held.recv_timeout(Duration::from_secs(2)).unwrap();

        // The draft submission already has a broker authority response in flight.
        // Deliver a separate authorized role write to advance the same Access epoch.
        let role = deliver_browser_request_directly(
            client,
            |boundary| {
                boundary.send_as_account(
                    "POST",
                    ROLES,
                    None,
                    Some(&json!({
                        "name":"Coverage operator",
                        "grants":[{"permission":"web_console"}]
                    })),
                    Some("console-owner"),
                    Some(browser),
                )
            },
            |request| app.fixture_deliver_to_access_handler(request),
        );
        assert_eq!(role.code, 201, "{}", role.body);
        authority.write_all(&snapshot).unwrap();
        drop(authority);
        (pending.join().unwrap(), role)
    });
    assert_eq!(
        (stale.code, stale.body["error"].as_str()),
        (403, Some("forbidden"))
    );
    assert_eq!(fs::read(&selector).unwrap(), before);
    assert_eq!(fs::read(&receipts).unwrap(), durable_draft);
    let pending = send("GET", &path, None, None);
    assert_eq!(pending.body, draft.body);
    assert_eq!(pending.headers["etag"], draft.headers["etag"]);
    assert_eq!(
        send(
            "DELETE",
            &role.headers["location"],
            Some(("If-Match", &role.headers["etag"])),
            None
        )
        .code,
        204
    );

    let submitted = submit_draft();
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

fn browser_port_lifecycle(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    client: &Client<'_>,
) {
    let edit = |method: &str, path: &str, body: Option<Value>, expected| {
        let basis = send("GET", path, None, None);
        assert_eq!(basis.code, 200, "{path}: {}", basis.body);
        let reply = send(method, path, Some(&basis.headers["etag"]), body);
        assert_eq!(reply.code, expected, "{method} {path}: {}", reply.body);
        client.ready();
        reply
    };
    let toggle =
        |enabled| json!([{"op":"replace","path":"/configuration/multiport","value":enabled}]);
    let site = send("GET", SITE_PATH, None, None);
    let multiport = site.body["configuration"]["multiport"].as_bool().unwrap();
    if !multiport {
        edit("PATCH", SITE_PATH, Some(toggle(true)), 202);
    }
    let collection = send("GET", PORTS, None, None);
    let original_members = &collection.body["configuration"]["members"];
    let created = edit(
        "POST",
        PORTS,
        Some(json!({"key":"spare", "configuration":{
            "name":"Spare", "inherit_from":"site", "enabled":false
        }})),
        201,
    );
    let resource = &created.headers["location"];
    let original = send("GET", resource, None, None);
    assert_eq!(original.body["configuration"]["name"], "Spare");
    let renamed = json!([{"op":"replace","path":"/configuration/name","value":"Backup"}]);
    edit("PATCH", resource, Some(renamed), 202);
    let saved = send("GET", resource, None, None);
    assert_eq!(saved.body["id"], original.body["id"]);
    assert_eq!(saved.body["configuration"]["name"], "Backup");
    assert_ne!(saved.headers["etag"], original.headers["etag"]);
    assert_eq!(
        send("DELETE", resource, Some(&original.headers["etag"]), None).code,
        412
    );
    edit("DELETE", resource, None, 202);
    assert_eq!(send("GET", resource, None, None).code, 404);
    assert_eq!(
        &send("GET", PORTS, None, None).body["configuration"]["members"],
        original_members
    );
    if !multiport {
        edit("PATCH", SITE_PATH, Some(toggle(false)), 202);
    }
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

fn edit_managed_account_first_name(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    path: &str,
) {
    let before = send("GET", path, None, None);
    assert_eq!(before.code, 200);
    assert_eq!(before.body["first_name"], "Riley");
    assert!(before.body["mailbox"].is_null());

    let cleared = send(
        "PATCH",
        path,
        Some(&before.headers["etag"]),
        Some(json!([{"op":"remove","path":"/first_name"}])),
    );
    assert_eq!(cleared.code, 200, "{}", cleared.body);
    assert_ne!(cleared.headers["etag"], before.headers["etag"]);
    let mut expected = before.body.clone();
    expected["first_name"] = json!("");
    expected["etag"] = json!(cleared.headers["etag"]);
    assert_eq!(cleared.body, expected);

    let member = send("GET", path, None, None);
    assert_eq!(member.code, 200);
    assert_eq!(member.body, expected);
    let listed = send("GET", USERS, None, None);
    assert_eq!(listed.code, 200);
    let items = listed.body["_embedded"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.contains(&expected));

    let renamed = send(
        "PATCH",
        path,
        Some(&member.headers["etag"]),
        Some(json!([{"op":"replace","path":"","value":{"first_name":"Robin"}}])),
    );
    assert_eq!(renamed.code, 200, "{}", renamed.body);
    assert_ne!(renamed.headers["etag"], member.headers["etag"]);
    expected["first_name"] = json!("Robin");
    expected["etag"] = json!(renamed.headers["etag"]);
    assert_eq!(renamed.body, expected);

    let restored = send(
        "PUT",
        path,
        Some(&renamed.headers["etag"]),
        Some(json!({"first_name":" Riley "})),
    );
    assert_eq!(restored.code, 200, "{}", restored.body);
    assert_ne!(restored.headers["etag"], renamed.headers["etag"]);
    expected = before.body;
    expected["etag"] = json!(restored.headers["etag"]);
    assert_eq!(restored.body, expected);
}

fn edit_managed_account_mailbox(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    path: &str,
) {
    let before = send("GET", path, None, None);
    assert_eq!(before.code, 200);
    assert!(before.body["mailbox"].is_null());
    let assigned = send(
        "PUT",
        path,
        Some(&before.headers["etag"]),
        Some(json!({"mailbox":{"number":"748","callsign":"N0TEST","pin":PIN}})),
    );
    assert_eq!(assigned.code, 200, "{}", assigned.body);
    assert_eq!(assigned.body["mailbox"]["number"], "748");
    assert_eq!(assigned.body["mailbox"]["pin_configured"], true);

    let clear_pin = json!({"op":"remove","path":"/mailbox/pin"});
    let current_tag = &assigned.headers["etag"];
    let refused = send("PATCH", path, Some(current_tag), Some(json!([clear_pin])));
    assert_eq!(refused.code, 422, "{}", refused.body);
    let retained = send("GET", path, None, None);
    assert_eq!(retained.body, assigned.body);
    assert_eq!(&retained.headers["etag"], current_tag);

    let removed = send(
        "PATCH",
        path,
        Some(current_tag),
        Some(json!([clear_pin, {"op":"replace","path":"/mailbox","value":null}])),
    );
    assert_eq!(removed.code, 200, "{}", removed.body);
    let saved = send("GET", path, None, None);
    let mut expected = before.body;
    expected["etag"] = json!(saved.headers["etag"]);
    assert_eq!(saved.body, expected);
    assert_ne!(saved.headers["etag"], before.headers["etag"]);
}

fn reject_mailbox_edit_with_unrecorded_activation(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    client: &Client<'_>,
    fixture: &Fixture,
    runtime: &RuntimeFixture,
) {
    let mailbox_before = send("GET", USER, None, None).body["mailbox"].clone();
    assert!(mailbox_before["number"].is_string());
    runtime.hold.store(true, Ordering::Release);
    let accepted = client.edit(
        "PATCH",
        SITE_PATH,
        Some(&json!([
            {"op":"replace","path":"/configuration/name","value":"Mailbox bookkeeping test"}
        ])),
    );
    assert_eq!(accepted.code, 202, "{}", accepted.body);
    let selector = fixture.0.join("state.json");
    let parked = selector.with_file_name("test-held-mailbox-selector");
    fs::rename(&selector, &parked).unwrap();
    let revision = runtime.confirm_pending();
    let until = Instant::now() + Duration::from_secs(5);
    let inhibited = loop {
        if runtime
            .inhibit_history
            .lock()
            .unwrap()
            .contains(&(Some(revision.clone()), Fault::DurabilityUnknown))
        {
            break true;
        }
        if Instant::now() >= until {
            break false;
        }
        thread::sleep(Duration::from_millis(2));
    };
    fs::rename(parked, &selector).unwrap();
    assert!(
        inhibited,
        "the missing receipt must fence the active revision"
    );
    assert_eq!(accepted.body["desired_revision"], revision);

    let status = client.get("/api/v1/health/").body["status"].clone();
    assert_eq!(status["active_revision"], revision);
    assert_eq!(status["desired_revision"], revision);
    assert_eq!(status["storage"], "storage_fault");
    assert_eq!(status["historical_activation"], "pending");
    let before = send("GET", USER, None, None);
    let state = fs::read(&selector).unwrap();
    let adoptions = runtime.adoptions.load(Ordering::Acquire);
    let refused = send(
        "PATCH",
        USER,
        Some(&before.headers["etag"]),
        Some(json!([
            {"op":"add","path":"/mailbox/number","value":mailbox_before["number"]},
            {"op":"add","path":"/mailbox/callsign","value":"K3TES"},
            {"op":"add","path":"/mailbox/pin","value":NEW_PIN}
        ])),
    );
    assert_eq!(refused.code, 503, "{}", refused.body);
    assert_eq!(refused.body["error"], "storage_fault");
    assert_eq!(send("GET", USER, None, None).body, before.body);
    assert_eq!(fs::read(&selector).unwrap(), state);
    assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions);

    let repaired = operation(
        client,
        json!({"submitted":true,"action":{"action":"apply_configuration"},
        "desired_etag":client.etag(DESIRED)}),
    );
    assert_eq!(
        repaired.body["receipt"]["state"], "completed",
        "{}",
        repaired.body
    );
    client.ready();
    assert_eq!(client.get(STORAGE).body["storage"], "ready");
}

fn delegated_account_cannot_edit_owner(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    client: &Client<'_>,
    username: &str,
    path: &str,
) {
    let managed = send("GET", path, None, None);
    let delegated = send(
        "PUT",
        path,
        Some(&managed.headers["etag"]),
        Some(json!({"roles":[ROLE, DELEGATED_ROLE]})),
    );
    assert_eq!(delegated.code, 200, "{}", delegated.body);
    assert_eq!(delegated.body["managed"], true);
    assert_eq!(delegated.body["roles"], json!([ROLE, DELEGATED_ROLE]));
    let owner = send("GET", USER, None, None);
    let operator = |method, tag, body: Option<&Value>| {
        client.send_as_account(
            method,
            USER,
            tag,
            body,
            Some("console-incoming"),
            Some(username),
        )
    };
    let visible = operator("GET", None, None);
    assert_eq!(visible.code, 200);
    assert_eq!(visible.body, owner.body);
    let rename = json!([{"op":"replace","path":"/first_name","value":"Taylor"}]);
    let denied = operator(
        "PATCH",
        Some(("If-Match", &visible.headers["etag"])),
        Some(&rename),
    );
    assert_eq!(denied.code, 403, "{}", denied.body);
    assert_eq!(denied.body["error"], "forbidden");
    assert_eq!(send("GET", USER, None, None).body, owner.body);
}

fn suspended_operator_cannot_submit_reload(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    client: &Client<'_>,
    events: &OperationAccountEvents,
) {
    let operator = send(
        "POST",
        USERS,
        None,
        Some(json!({
            "username":"departing","password":"fixture-password","roles":[ROLE, DELEGATED_ROLE]
        })),
    );
    assert_eq!(operator.code, 201, "{}", operator.body);
    let account = &operator.headers["location"];
    let username = format!(
        "departing+{}",
        operator.body["account_id"].as_str().unwrap()
    );
    let browser = |method, path, condition, body: Option<&Value>| {
        client.send_as_account(
            method,
            path,
            condition,
            body,
            Some("console-departing"),
            Some(&username),
        )
    };

    let desired = browser("GET", DESIRED, None, None);
    let working = browser("GET", STORAGE, None, None);
    let operations = browser("GET", "/api/v1/operations/", None, None);
    assert_eq!(
        (desired.code, working.code, operations.code),
        (200, 200, 200)
    );
    let boot = operations.body["boot_id"].as_str().unwrap();
    let id = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
    let path = format!("/api/v1/operations/{boot}/{id}/");
    let body = json!({"configuration":{
        "submitted":false, "action":{"action":"reload_configuration"},
        "desired_etag":desired.headers["etag"],
        "working_fingerprint":working.body["working_fingerprint"]
    }});
    let created = browser("PUT", &path, Some(("If-None-Match", "*")), Some(&body));
    assert_eq!(created.code, 200, "{}", created.body);
    let draft = browser("GET", &path, None, None);
    assert_eq!(draft.code, 200);
    assert_eq!(draft.body["receipt"]["state"], "draft");

    // Observe an established delegated stream before the external suspension.
    let mut stream = Command::new("python3")
        .args(["-c", include_str!("../../status_websocket.py")])
        .arg(client.pki)
        .arg(client.port.to_string())
        .args(["/api/v1/status/stream/?site=true", "", &username])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0; 6];
    stream
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .unwrap();
    assert_eq!(&ready, b"ready\n");

    // The front end and writer each read the account by name. Suspend the
    // account after the writer captures its result and before the ID lookup.
    events
        .browser_lookups_before_suspension
        .store(2, Ordering::Release);
    let submit = json!([{"op":"replace","path":"/configuration/submitted","value":true}]);
    let refused = browser(
        "PATCH",
        &path,
        Some(("If-Match", &draft.headers["etag"])),
        Some(&submit),
    );
    assert_eq!(refused.code, 403, "{}", refused.body);
    assert_eq!(refused.body["error"], "forbidden");
    assert!(events.missing_operator.load(Ordering::Acquire));
    assert!(stream.wait().unwrap().success(), "revoked status stream");

    let retained = send("GET", &path, None, None);
    assert_eq!(retained.body, draft.body);
    assert_eq!(retained.headers["etag"], draft.headers["etag"]);
    assert_eq!(
        send("GET", DESIRED, None, None).headers["etag"],
        desired.headers["etag"]
    );
    let disabled = send("GET", account, None, None);
    assert_eq!(disabled.body["enabled"], false);
    assert_eq!(
        send("DELETE", account, Some(&disabled.headers["etag"]), None).code,
        204
    );
}

fn retire_managed_account(
    send: &impl Fn(&str, &str, Option<&str>, Option<Value>) -> Reply,
    path: &str,
    browser_root: impl Fn() -> Reply,
) {
    let before = send("GET", path, None, None);
    assert_eq!(before.code, 200);
    assert_eq!(before.body["first_name"], "Riley");
    let tag = &before.headers["etag"];
    for (edit, expected) in [
        (
            json!({"op":"test","path":"/first_name","value":"Robin"}),
            409,
        ),
        (
            json!({"op":"replace","path":"/display_name","value":"Robin"}),
            422,
        ),
        (
            json!({"op":"replace","path":"/first_name","value":"x".repeat(65)}),
            422,
        ),
    ] {
        let rejected = send("PATCH", path, Some(tag), Some(json!([edit])));
        assert_eq!(rejected.code, expected, "{}", rejected.body);
    }
    let retained = send("GET", path, None, None);
    assert_eq!(retained.body, before.body);
    assert_eq!(&retained.headers["etag"], tag);
    let disabled = send(
        "PATCH",
        path,
        Some(tag),
        Some(json!([{"op":"replace","path":"/enabled","value":false}])),
    );
    assert_eq!(disabled.code, 200, "{}", disabled.body);
    assert_eq!(disabled.body["enabled"], false);
    assert_eq!(browser_root().code, 403);
    assert_eq!(
        send("DELETE", path, Some(&disabled.headers["etag"]), None).code,
        204
    );
    assert_eq!(send("GET", path, None, None).code, 404);
    assert_eq!(browser_root().code, 403);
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
    runtime.commissioning_enabled.store(true, Ordering::Release);
    let webrtc = crate::management::webrtc_session::transport::Sessions::new(
        std::sync::Weak::new(),
        std::net::Ipv4Addr::LOCALHOST.into(),
        None,
    )
    .unwrap();
    let app = Coordinator::for_service_with_access(
        store,
        KeyId::new("example").unwrap(),
        Arc::clone(&runtime),
        Arc::new(inputs()),
        Some(Box::new(webrtc)),
        Some(Arc::new(Access::new(config))),
        Some(Arc::new(voice)),
    )
    .unwrap();
    let stop = AtomicBool::new(false);
    let queued_lookups = AtomicUsize::new(0);
    let operation_account_events = OperationAccountEvents::default();
    thread::scope(|scope| {
        scope.spawn(|| {
            broker_with_authority_change(
                account_listener,
                &stop,
                Some(&queued_lookups),
                Some(AuthorityEvent::Operations(&operation_account_events)),
            );
        });
        scope.spawn(|| {
            while !stop.load(Ordering::Acquire) {
                if !scenario.listener.poll(&app, scenario.inbox) {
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
        scenario.client.ready();
        let site = scenario.client.get(SITE_PATH);
        let adoptions = runtime.adoptions.load(Ordering::Acquire);
        let refused_write = scenario.client.send_as_account(
            "PUT",
            SITE_PATH,
            Some(("If-Match", &site.headers["etag"])),
            Some(&json!({"configuration":{"name":"Queued edit","inherit_from":null}})),
            Some("console-queued-editor"),
            Some("queued-editor"),
        );
        assert_eq!(refused_write.code, 403, "{}", refused_write.body);
        assert_eq!(refused_write.body["error"], "forbidden");
        assert_eq!(queued_lookups.load(Ordering::Relaxed), 2);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions);
        assert_eq!(scenario.client.get(SITE_PATH).body, site.body);

        assert_eq!(original.code, 200);
        assert_eq!(original.body["managed"], false);
        assert_eq!(send("GET", "/api/v1/health/", None, None).code, 200);
        let keys_before = send("GET", API_KEYS, None, None);
        assert_eq!(keys_before.code, 200);
        let method_refusal = send("PUT", API_KEYS, None, Some(json!({})));
        assert_eq!(method_refusal.code, 405);
        assert_eq!(method_refusal.body["error"], "method_not_allowed");
        access_handler_rejections(&app, scenario.client, &browser);
        assert_eq!(send("GET", API_KEYS, None, None).body, keys_before.body);
        reject_html(USER);
        assert_eq!(
            send("GET", &format!("{USER}?details=true"), None, None).code,
            400
        );
        assert_eq!(send("POST", USER, None, Some(json!({}))).code, 405);
        let wrong_issuer =
            scenario
                .client
                .send_raw_with_identity("GET", USER, None, None, true, |request| {
                    request.args([
                        "--header",
                        "Origin: https://console.local",
                        "--header",
                        "X-Rpt-Advanced-Oidc-Issuer: https://fixture.local/realms/another",
                        "--header",
                        "X-Rpt-Advanced-Oidc-Subject: console-owner",
                        "--header",
                        &format!("X-Rpt-Advanced-Linux-Username: {browser}"),
                    ]);
                });
        assert_eq!(wrong_issuer.code, 403);
        assert_eq!(
            serde_json::from_slice::<Value>(&wrong_issuer.body).unwrap()["error"],
            "forbidden",
        );
        let unavailable = scenario.client.send_as_account(
            "GET",
            USER,
            None,
            None,
            Some("console-broker-outage"),
            Some("broker-unavailable"),
        );
        assert_eq!(unavailable.code, 503, "{}", unavailable.body);
        assert_eq!(unavailable.body["error"], "unavailable");
        assert_eq!(
            send("GET", "/api/v1/access/users/Invalid/", None, None).code,
            404
        );
        for asserted in ["invalid name", "owner+invalid-id"] {
            assert_eq!(
                scenario
                    .client
                    .send_as_account(
                        "GET",
                        USER,
                        None,
                        None,
                        Some("console-owner"),
                        Some(asserted),
                    )
                    .code,
                403
            );
        }
        let invalid_patch = send(
            "PATCH",
            USER,
            Some(&original.headers["etag"]),
            Some(json!({"op":"replace","path":"/first_name","value":"Changed"})),
        );
        assert_eq!(invalid_patch.code, 400, "{}", invalid_patch.body);
        assert_eq!(invalid_patch.body["error"], "malformed");
        assert_eq!(send("GET", USER, None, None).body, original.body);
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

        let state = scenario.fixture.0.join("state.json");
        let accepted = fs::read(&state).unwrap();
        let adoptions = runtime.adoptions.load(Ordering::Acquire);
        let refused = send(
            "PATCH",
            USER,
            Some(&account.headers["etag"]),
            Some(json!([
                {"op":"replace","path":"/first_name","value":"Broker refuses edit"},
                {"op":"replace","path":"/mailbox/callsign","value":"N1TEST"}
            ])),
        );
        assert_eq!(refused.code, 503, "{}", refused.body);
        assert_eq!(refused.body["error"], "unavailable");
        assert_eq!(fs::read(&state).unwrap(), accepted);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions);
        assert_eq!(send("GET", USER, None, None).body, account.body);

        let working = scenario.fixture.0.join("working");
        fs::set_permissions(&working, fs::Permissions::from_mode(0o755)).unwrap();
        let unsafe_working = send(
            "PATCH",
            USER,
            Some(&account.headers["etag"]),
            Some(json!([{"op":"replace","path":"/mailbox/callsign","value":"N1TEST"}])),
        );
        fs::set_permissions(&working, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(unsafe_working.code, 503, "{}", unsafe_working.body);
        assert_eq!(unsafe_working.body["error"], "storage_fault");
        assert_eq!(send("GET", USER, None, None).body, account.body);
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
        graph_and_voicemail_handler_rejections(&app, &send, scenario.client, &browser, session);
        let session = &recorded_media(
            &runtime,
            &send,
            scenario.client,
            &browser,
            session,
            &voice_root,
        );

        let invalid_name = send(
            "POST",
            USERS,
            None,
            Some(json!({"username":"Operator","password":"fixture-password"})),
        );
        assert_eq!(invalid_name.code, 422, "{}", invalid_name.body);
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
        let locales = &incoming_root.body["_embedded"]["rpt:message-locales"]["locales"];
        assert!(locales.as_array().unwrap().contains(&json!("en-US")));
        let rejected_root_edit = send("POST", "/api/v1/", None, Some(json!({})));
        assert_eq!(rejected_root_edit.code, 405, "{}", rejected_root_edit.body);
        assert_eq!(rejected_root_edit.body["error"], "method_not_allowed");
        assert_eq!(send("GET", "/api/v1/", None, None).body, owner_root.body);
        let denied_announcement = scenario.client.send_as_account(
            "POST",
            ANNOUNCEMENTS,
            None,
            Some(&json!({"minutes":15,"pcm_s16le_48000":recording(48_000)})),
            Some("console-incoming"),
            Some(&other),
        );
        assert_eq!(denied_announcement.code, 403);
        assert_eq!(denied_announcement.body["error"], "forbidden");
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
        edit_managed_account_first_name(&send, &added.headers["location"]);
        let registered = port(scenario.client);
        let port_id = registered.trim_end_matches('/').rsplit('/').next().unwrap();
        machine_credentials(&send, scenario.client, &other, port_id);
        recorded_private_announcement(
            &app,
            &runtime,
            scenario.client,
            port_id.parse().unwrap(),
            &voice_root,
            &scenario.fixture.0.join("state.json"),
            &send,
        );
        role_collection(&send, port_id, &operation_account_events);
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
        let owner = send("GET", USER, None, None);
        assert_eq!(owner.code, 200);
        assert_eq!(owner.body["mailbox"]["callsign"], "K1RAD");
        let active = runtime.observed().active_revision;
        let adoptions = runtime.adoptions.load(Ordering::Acquire);
        let correct = prior_working(&scenario.fixture.0, &id.to_string());
        runtime.rollback.store(true, Ordering::Release);
        let rolled_back = send(
            "PATCH",
            USER,
            Some(&owner.headers["etag"]),
            Some(json!([{"op":"replace","path":"/mailbox/callsign","value":"N1TEST"}])),
        );
        assert_eq!(rolled_back.code, 409, "{}", rolled_back.body);
        assert_eq!(rolled_back.body["error"], "conflict");
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions + 1);
        assert_eq!(runtime.observed().active_revision, active);
        correct();
        let restored = reload_working(scenario.client);
        assert_eq!(
            restored.body["receipt"]["state"], "completed",
            "{}",
            restored.body
        );
        scenario.client.ready();
        assert_eq!(
            send("GET", USER, None, None).body["mailbox"],
            owner.body["mailbox"]
        );

        browser_reload(
            &app,
            scenario.client,
            scenario.fixture,
            &browser,
            &operation_account_events,
        );
        owned_mailbox_announcement_ports(&send, scenario.client, id, port_id);
        browser_port_lifecycle(&send, scenario.client);
        let managed = &added.headers["location"];
        edit_managed_account_mailbox(&send, managed);
        delegated_account_cannot_edit_owner(&send, scenario.client, &other, managed);
        suspended_operator_cannot_submit_reload(&send, scenario.client, &operation_account_events);
        retire_managed_account(&send, managed, || get_as_incoming("/api/v1/"));
        let owner = send("GET", USER, None, None);
        assert_eq!(owner.code, 200);
        let mailbox = send(
            "PATCH",
            USER,
            Some(&owner.headers["etag"]),
            Some(json!([
                {"op":"add","path":"/mailbox/number","value":"74199"},
                {"op":"add","path":"/mailbox/callsign","value":"K1RAD"},
                {"op":"add","path":"/mailbox/pin","value":NEW_PIN}
            ])),
        );
        assert_eq!(mailbox.code, 200, "{}", mailbox.body);
        assert_eq!(mailbox.body["mailbox"]["number"], "74199");
        reject_mailbox_edit_with_unrecorded_activation(
            &send,
            scenario.client,
            scenario.fixture,
            &runtime,
        );

        let mailbox_before = send("GET", USER, None, None).body["mailbox"].clone();
        assert!(mailbox_before["number"].is_string());
        let (private_index, selected_revision) = {
            let files = WorkingFiles::open(&scenario.fixture.0).unwrap();
            let guard = files.try_edit().unwrap();
            let selected = Transaction::new(&guard, LIMITS).inspect().unwrap();
            let reference = selected.desired.manifest().private().unwrap();
            (
                scenario.fixture.0.join(format!(
                    "private/{}/{}.sealed.json",
                    reference.record, reference.version
                )),
                selected.state.desired.revision.as_str().to_owned(),
            )
        };
        let saved = fs::read(&private_index).unwrap();
        fs::write(&private_index, b"incomplete fixture record").unwrap();
        let storage = scenario.client.get(STORAGE);
        let desired = scenario.client.get(DESIRED);
        fs::write(&private_index, saved).unwrap();
        assert_eq!(storage.code, 200);
        assert_eq!(storage.body["secrets_state"], "error");
        assert_eq!(desired.code, 200);
        assert_eq!(desired.body["desired_revision"], selected_revision);
        assert_eq!(scenario.client.get(STORAGE).body["secrets_state"], "ready");

        let prior = send("GET", USER, None, None);
        let active = runtime.observed().active_revision;
        let adoptions = runtime.adoptions.load(Ordering::Acquire);
        let working = scenario.fixture.0.join("working");
        *runtime.damage_working.lock().unwrap() = Some(working.clone());
        let failed = send(
            "PATCH",
            USER,
            Some(&prior.headers["etag"]),
            Some(json!([
                {"op":"add","path":"/first_name","value":"Publication Test"},
                {"op":"add","path":"/mailbox/number","value":mailbox_before["number"]},
                {"op":"add","path":"/mailbox/callsign","value":"K2TES"},
                {"op":"add","path":"/mailbox/pin","value":NEW_PIN}
            ])),
        );
        let parked = working.with_file_name("test-held-working");
        if parked.exists() {
            fs::rename(parked, &working).unwrap();
        }
        assert_eq!(failed.code, 503, "{}", failed.body);
        assert_eq!(failed.body["error"], "durability_unknown");
        let pending = scenario.client.get(DESIRED).body["desired_revision"].clone();
        assert_ne!(pending, selected_revision);
        assert_eq!(runtime.observed().active_revision, active);
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions);
        let accepted = send("GET", USER, None, None);
        assert_eq!(accepted.code, 200, "{}", accepted.body);
        assert_eq!(accepted.body["first_name"], "Publication Test");
        assert_eq!(accepted.body["mailbox"]["callsign"], "K2TES");
        assert_eq!(accepted.body["mailbox"]["number"], mailbox_before["number"]);
        assert_eq!(accepted.body["mailbox"]["pin_configured"], true);

        let applied = operation(
            scenario.client,
            json!({"submitted":true,"action":{"action":"apply_configuration"},
            "desired_etag":scenario.client.etag(DESIRED)}),
        );
        assert_eq!(applied.code, 200, "{}", applied.body);
        assert_eq!(applied.body["receipt"]["state"], "completed");
        assert_eq!(
            runtime.observed().active_revision.as_deref(),
            pending.as_str()
        );
        assert_eq!(runtime.adoptions.load(Ordering::Acquire), adoptions + 1);
        assert_eq!(send("GET", USER, None, None).body, accepted.body);
    });
}

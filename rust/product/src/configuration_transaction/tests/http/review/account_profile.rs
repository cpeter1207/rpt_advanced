//! Browser-authorized account editing uses the real guarded configuration and PIN store.
use super::*;
use crate::{
    management::access::{Access, AccessProvisioning},
    voice_storage::VoiceStore,
};
use rpt_advanced_core::config::{
    resources::profiles::credentials::CredentialSlot, verify_mailbox_pin,
};
use std::{
    io::{Read, Write},
    os::unix::net::UnixListener,
};

const OWNER: &str = "b9f08fb4-707c-4ae0-bd2f-6490ea38ace1";
const ROLE: &str = "b902bd11-8064-443a-89f7-ddbbc6d7d27f";
const GROUP: &str = "e81ebfe7-4608-4717-bdad-32a0bfd94f96";
const USERS: &str = "/api/v1/access/users/";
const USER: &str = "/api/v1/access/users/owner/";
const GROUPS: &str = "/api/v1/access/role-groups/";
const VOICE: &str = "/api/v1/voice-messaging/sessions/";
const PIN: &str = "053247";
const NEW_PIN: &str = "067824";

fn broker(listener: UnixListener, stop: &AtomicBool) {
    let mut revision = 0;
    let mut users = BTreeMap::from([(
        "owner".to_owned(),
        json!({
            "username":"owner","managed":false,"account_id":OWNER,
            "roles":[],"role_groups":[],"enabled":true,"effective_grants":[
                {"permission":"account_administration"},{"permission":"account_lifecycle"},
                {"permission":"web_console"}
            ]
        }),
    )]);
    let mut group = Value::Null;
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
            json!({"result":row})
        };
        let reply = match operation {
            "get" | "authority" => {
                if operation == "authority" {
                    assert_eq!(request["id"], OWNER);
                }
                public(users[name].clone(), revision)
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
                    public(row.clone(), revision)
                }
            }
            "policy-create" | "policy-edit" if request["kind"] == "role_groups" => {
                assert_eq!(request["actor"], OWNER);
                group = request["value"].clone();
                group["id"] = json!(GROUP);
                revision += 1;
                public(group.clone(), revision)
            }
            "policy-get" if request["id"] == GROUP => public(group.clone(), revision),
            _ => panic!("unexpected account fixture operation"),
        };
        connection
            .write_all(&serde_json::to_vec(&reply).unwrap())
            .unwrap();
    }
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

pub(super) fn run(scenario: &mut Scenario<'_>) {
    let account_socket = scenario.fixture.0.join("account-fixture.sock");
    let account_listener = UnixListener::bind(&account_socket).unwrap();
    account_listener.set_nonblocking(true).unwrap();
    let config: AccessProvisioning = serde_json::from_value(json!({
        "account_socket": account_socket,
        "issuer":"https://fixture.local/realms/test"
    }))
    .unwrap();
    let app = Coordinator::for_service_with_access(
        scenario.fixture.managed_store().unwrap(),
        KeyId::new("example").unwrap(),
        Arc::new(RuntimeFixture::default()),
        Arc::new(inputs()),
        None,
        Some(Arc::new(Access::new(config))),
        Some(Arc::new(
            VoiceStore::open(scenario.fixture.0.join("voice-fixture"), Default::default()).unwrap(),
        )),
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
        let edited_group = send(
            "PATCH",
            group_path,
            Some(&created_group.headers["etag"]),
            Some(json!([{"op":"replace","path":"/users","value":[]}])),
        );
        assert_eq!(edited_group.code, 200, "{}", edited_group.body);
        assert_eq!(edited_group.body["users"], json!([]));
    });
}

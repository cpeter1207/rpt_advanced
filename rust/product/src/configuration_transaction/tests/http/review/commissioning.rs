//! Exercise commissioned port ownership through the guarded store and real HAL routes.
use super::*;
use crate::management::access::{Access, AccessProvisioning};
use std::{io::Read, os::unix::net::UnixListener};

const ACCOUNT: &str = "aa1d1fa8-0dd6-408e-a6a9-497c4c6de40a";
const COLLECTION: &str = "/api/v1/commissioning/";

fn broker(listener: UnixListener, stopping: &AtomicBool) {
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
        assert_eq!(
            send("GET", "/api/v1/", None, None).body["_links"]["rpt:commissioning"]["href"],
            COLLECTION
        );
        let inventory = send("GET", COLLECTION, None, None);
        assert_eq!(inventory.code, 200, "{}", inventory.body);
        assert_eq!(inventory.body["site_mode_writable"], true);
        assert_eq!(inventory.body["interfaces"][0]["available"], true);
        let selector = inventory.body["interfaces"][0]["id"].as_str().unwrap();
        let opened = send(
            "POST",
            COLLECTION,
            None,
            Some(json!({"interface_id":selector})),
        );
        assert_eq!(opened.code, 201, "{}", opened.body);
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
        let staged = send("POST", session, Some(first_etag), Some(draft));
        assert_eq!(staged.code, 200, "{}", staged.body);
        assert_ne!(staged.headers["etag"], *first_etag);
        assert_eq!(staged.body["settings"]["name"], "Fixture Commissioned");
        let keyed = send(
            "POST",
            session,
            Some(&staged.headers["etag"]),
            Some(json!({"action":"test","signal":"reference"})),
        );
        assert_eq!(keyed.code, 200, "{}", keyed.body);
        assert_eq!(keyed.body["observations"]["ptt_requested"], true);
        let stopped = send(
            "POST",
            session,
            Some(&keyed.headers["etag"]),
            Some(json!({"action":"stop"})),
        );
        assert_eq!(stopped.code, 200, "{}", stopped.body);
        assert_eq!(stopped.body["observations"]["ptt_requested"], false);
        assert_eq!(
            send("GET", PORTS, None, None).body["configuration"]["members"],
            json!([])
        );

        let accepted = send(
            "POST",
            session,
            Some(&stopped.headers["etag"]),
            Some(json!({"action":"save"})),
        );
        assert_eq!(accepted.code, 201, "{}", accepted.body);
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
    });
}

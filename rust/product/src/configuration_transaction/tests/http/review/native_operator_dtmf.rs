//! A connected console account submits and replays one read-only keypad operation.
use super::super::account_profile::{OWNER, broker};
use super::*;
use std::os::unix::net::UnixListener;

const STATUS: &str = "*70#";

pub(in super::super) fn run(scenario: &PairedScenario<'_>) {
    let socket = scenario.fixture.0.join("acct.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (mut provision, address) = provisioning_with_browser(scenario, true);
    provision["access"] =
        json!({"account_socket":socket,"issuer":"https://fixture.local/realms/test"});
    let document = scenario.client.pki.join("operator-dtmf.json");
    fs::write(&document, serde_json::to_vec(&provision).unwrap()).unwrap();
    fs::set_permissions(&document, fs::Permissions::from_mode(0o600)).unwrap();
    let client = Client {
        pki: scenario.client.pki,
        port: address.port(),
        proxy: None,
    };
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| broker(listener, &stop));
        let _stop = Stop(&stop);
        let mut process = managed_asl::start(&document);
        managed_asl::wait_service(&client, address, &mut process);
        let radio = port(&client);
        let station = radio.trim_end_matches('/').rsplit('/').next().unwrap();
        put(
            &client,
            &format!("{radio}interface/"),
            json!({"audio":{"device_identifier":"3-1"}}),
        );
        put(
            &client,
            &format!("{radio}radio/"),
            json!({"duplex_mode":"half"}),
        );
        put(
            &client,
            &format!("{radio}rx/signaling/"),
            json!({"squelch":{"source":"radio_interface_gpio","enabled":true}}),
        );
        put(
            &client,
            &format!("{radio}tx/signaling/"),
            json!({"ptt":{"source":"radio_interface_gpio"}}),
        );
        let enabled = edit(
            &client,
            "PUT",
            &radio,
            json!({"configuration":{"name":"Radio","inherit_from":"site","enabled":true}}),
        );
        let revision = enabled.body["desired_revision"].as_str().unwrap();
        managed_asl::confirmed(&client, revision, station);

        let username = format!("owner+{OWNER}");
        let browser =
            |method: &str, path: &str, condition: Option<(&str, &str)>, body: Option<&Value>| {
                client.send_as_account(
                    method,
                    path,
                    condition,
                    body,
                    Some("console-owner"),
                    Some(&username),
                )
            };
        let collection = browser("GET", "/api/v1/operations/", None, None);
        assert_eq!(collection.code, 200);
        let boot = collection.body["boot_id"].as_str().unwrap();
        let id = rptadv_peer_support::working_files::transaction::new_identity()
            .unwrap()
            .to_string();
        let path = format!("/api/v1/operations/{boot}/{id}/");
        let body = json!({"configuration":{
            "submitted":true,"expected_active_revision":revision,"targets":[station],
            "action":{"action":"execute_dtmf","digits":STATUS}
        }});
        let create = Some(("If-None-Match", "*"));
        let submitted = browser("PUT", &path, create, Some(&body));
        assert_eq!(submitted.code, 200, "{}", submitted.body);
        assert_eq!(submitted.body["receipt"]["state"], "completed");
        let outcomes = submitted.body["receipt"]["outcomes"].as_array().unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0]["target"], station);
        assert_eq!(outcomes[0]["outcome"], "admitted");
        assert!(
            submitted.body["configuration"]["action"]
                .get("digits")
                .is_none()
        );

        let ledger = scenario.fixture.0.join("operations.json");
        let saved = fs::read(&ledger).unwrap();
        let durable: Value = serde_json::from_slice(&saved).unwrap();
        let record = durable["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["request"] == id)
            .unwrap();
        assert_eq!(record["boot"], boot);
        assert_eq!(record["phase"], "completed");
        assert_eq!(record["outcomes"][station], "admitted");
        assert_eq!(record["configuration"], submitted.body["configuration"]);
        assert!(
            !saved
                .windows(STATUS.len())
                .any(|bytes| bytes == STATUS.as_bytes())
        );
        let replay = browser("PUT", &path, create, Some(&body));
        assert_eq!(replay.code, 200);
        assert_eq!(replay.body, submitted.body);
        // A trusted CLI connection has its own operation identity.
        assert_eq!(client.send("PUT", &path, create, Some(&body)).code, 403);
        let retained = browser("GET", &path, None, None);
        assert_eq!(retained.code, 200);
        assert_eq!(retained.body, submitted.body);
        assert_eq!(fs::read(ledger).unwrap(), saved);

        process.signal("-TERM");
        wait_stopped(&mut process);
    });
}

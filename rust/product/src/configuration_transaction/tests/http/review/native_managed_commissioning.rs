//! Verify provisional ownership and activation through the standalone HAL.
use super::super::commissioning::{ACCOUNT, broker};
use super::*;
use std::os::unix::net::UnixListener;

const DEVICE: &str = "3-1";

pub(in super::super) fn run(scenario: &Scenario<'_>) {
    let socket = scenario.fixture.0.join("acct.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (mut provision, address) = provisioning_with_browser(scenario, true);
    provision["access"] =
        json!({"account_socket":socket,"issuer":"https://fixture.local/realms/test"});
    let document = scenario.client.pki.join("managed-commissioning.json");
    fs::write(&document, serde_json::to_vec(&provision).unwrap()).unwrap();
    fs::set_permissions(&document, fs::Permissions::from_mode(0o600)).unwrap();
    let client = Client {
        pki: scenario.client.pki,
        port: address.port(),
        proxy: None,
    };

    let stopping = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| broker(listener, &stopping));
        let _stop = Stop(&stopping);
        let mut process = managed_asl::start(&document);
        managed_asl::wait_service(&client, address, &mut process);
        let account = format!("commissioner+{ACCOUNT}");
        let send = |method: &str, path: &str, etag: Option<&str>, body: Option<&Value>| {
            client.send_as_account(
                method,
                path,
                etag.map(|tag| ("If-Match", tag)),
                body,
                Some("console-commissioner"),
                Some(&account),
            )
        };
        let entry = send("GET", "/api/v1/", None, None);
        let collection = entry.body["_links"]["rpt:commissioning"]["href"]
            .as_str()
            .expect("active native station binding advertises commissioning");
        let interface = || {
            let inventory = send("GET", collection, None, None);
            assert_eq!(inventory.code, 200, "{}", inventory.body);
            inventory.body["interfaces"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["device_identifier"] == DEVICE)
                .expect("fixture's GPIO and audio descriptors resolve the same USB device")
                .clone()
        };
        let discovered = interface();
        assert_eq!(discovered["available"], true);
        assert_eq!(discovered["audio"]["capture_index"], 2);
        assert_eq!(discovered["audio"]["playback_index"], 3);
        assert_eq!(discovered["capabilities"]["capture_gain"], true);
        let missing = send(
            "POST",
            collection,
            None,
            Some(&json!({"interface_id":"absent-commissioning-interface"})),
        );
        assert_eq!(missing.code, 503, "{}", missing.body);
        let select = json!({"interface_id":discovered["id"], "preset":"standard_usb"});
        let open = || {
            let opened = send("POST", collection, None, Some(&select));
            assert_eq!(opened.code, 201, "{}", opened.body);
            assert_eq!(opened.body["interface"]["device_identifier"], DEVICE);
            assert!(opened.body["sa818_devices"].is_array());
            opened
        };
        let opened = open();
        let session = &opened.headers["location"];
        assert_eq!(interface()["available"], false);
        assert_eq!(
            client.get(PORTS).body["configuration"]["members"],
            json!([])
        );
        let sampled = send(
            "POST",
            session,
            Some(&opened.headers["etag"]),
            Some(&json!({"action":"measure","kind":"noise"})),
        );
        assert_eq!(sampled.code, 200, "{}", sampled.body);
        assert_eq!(sampled.body["result"]["kind"], "noise");
        wait_until(|| {
            let snapshot = send("GET", session, None, None);
            assert_eq!(snapshot.code, 200, "{}", snapshot.body);
            assert_eq!(snapshot.headers["etag"], sampled.headers["etag"]);
            snapshot.body["observations"]["raw_peak_dbfs"].is_number()
        });
        let closed = send("DELETE", session, Some(&sampled.headers["etag"]), None);
        assert_eq!(closed.code, 204, "{}", closed.body);
        assert_eq!(interface()["available"], true);
        assert_eq!(
            client.get(PORTS).body["configuration"]["members"],
            json!([])
        );

        let reopened = open();
        let session = &reopened.headers["location"];
        assert_ne!(session, &opened.headers["location"]);
        let staged = send(
            "POST",
            session,
            Some(&reopened.headers["etag"]),
            Some(&json!({"action":"settings","settings":{
                "name":"Commissioned fixture radio","callsign":"N0FIX","capture_gain":480
            }})),
        );
        assert_eq!(staged.code, 200, "{}", staged.body);
        assert_eq!(staged.body["settings"]["capture_gain"], 480);
        let saved = send(
            "POST",
            session,
            Some(&staged.headers["etag"]),
            Some(&json!({"action":"save"})),
        );
        assert_eq!(saved.code, 201, "{}", saved.body);
        let id = saved.body["created"].as_str().unwrap();
        let revision = saved.body["desired_revision"].as_str().unwrap();
        let port = &saved.headers["location"];
        assert_eq!(port, &format!("{PORTS}{id}/"));
        managed_asl::confirmed(&client, revision, id);
        assert_eq!(client.get(port).body["configuration"]["callsign"], "N0FIX");
        assert_eq!(interface()["available"], false);

        process.signal("-TERM");
        wait_stopped(&mut process);
        assert!(
            WorkingFiles::open(&scenario.fixture.0)
                .unwrap()
                .try_writer_lease()
                .is_ok()
        );
    });
}

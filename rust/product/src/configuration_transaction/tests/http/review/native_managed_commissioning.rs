//! Verify provisional ownership and activation through the standalone HAL.
use super::super::commissioning::{ACCOUNT, broker};
use super::*;
use std::os::unix::net::UnixListener;

const DEVICE: &str = "3-1";

pub(in super::super) fn run(scenario: &PairedScenario<'_>, case: &str) {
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
        match case {
            "standalone-managed-commissioning-audio-shapes" => {
                return review_audio_shapes(&document, address, &client, send);
            }
            "standalone-managed-commissioning-serial" => {
                return review_serial(&document, address, &client, send);
            }
            _ => {}
        }
        let mut process = managed_asl::start(&document);
        managed_asl::wait_service(&client, address, &mut process);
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
        for (selection, status) in [
            (
                json!({"interface_id":"absent-commissioning-interface"}),
                503,
            ),
            (
                json!({"manual":{"backend":"alsa","device_identifier":"default"}}),
                422,
            ),
            (
                json!({"manual":{"backend":"alsa","device_identifier":"hw:1,0"}}),
                503,
            ),
        ] {
            // These invalid selectors cannot acquire a lease or change the port inventory.
            let rejected = after_startup(&client, PORTS, |_| {
                send("POST", collection, None, Some(&selection))
            });
            assert_eq!(rejected.code, status, "{}", rejected.body);
        }
        let select = json!({"interface_id":discovered["id"], "preset":"standard_usb"});
        let manual = json!({"manual":{"backend":"usb","device_identifier":discovered["location"]}});
        let open = |selection: &Value| {
            let opened = send("POST", collection, None, Some(selection));
            assert_eq!(opened.code, 201, "{}", opened.body);
            assert_eq!(opened.body["interface"]["device_identifier"], DEVICE);
            assert_eq!(opened.body["interface"]["audio"], discovered["audio"]);
            assert!(opened.body["sa818_devices"].is_array());
            opened
        };
        let opened = open(&select);
        let session = &opened.headers["location"];
        assert_eq!(interface()["available"], false);
        let occupied = client.send_as_account(
            "POST",
            collection,
            None,
            Some(&manual),
            Some("another-console-commissioner"),
            Some(&account),
        );
        assert_eq!(occupied.code, 409, "{}", occupied.body);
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

        let reopened = open(&manual);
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
        let assigned = send("POST", collection, None, Some(&manual));
        assert_eq!(assigned.code, 409, "{}", assigned.body);

        let retest = open(&json!({"existing_port":id}));
        assert_eq!(retest.body["settings"]["callsign"], "N0FIX");
        let released = send(
            "DELETE",
            &retest.headers["location"],
            Some(&retest.headers["etag"]),
            None,
        );
        assert_eq!(released.code, 204, "{}", released.body);
        managed_asl::confirmed(&client, revision, id);
        assert_eq!(
            client.get(PORTS).body["configuration"]["members"],
            json!([id])
        );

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

fn review_audio_shapes(
    document: &Path,
    address: std::net::SocketAddr,
    client: &Client<'_>,
    send: impl Fn(&str, &str, Option<&str>, Option<&Value>) -> Reply,
) {
    for mode in ["mono", "missing-mixers", "unavailable-stream"] {
        let mut process =
            managed_asl::start_with(document, Some(("RPTADV_TEST_COMMISSIONING_AUDIO", mode)));
        managed_asl::wait_service(client, address, &mut process);
        let link = send("GET", "/api/v1/", None, None);
        let collection = link.body["_links"]["rpt:commissioning"]["href"]
            .as_str()
            .unwrap();
        let inventory = send("GET", collection, None, None);
        assert_eq!(inventory.code, 200, "{mode}: {}", inventory.body);
        let entries = inventory.body["interfaces"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{mode}: {}", inventory.body);
        let interface = &entries[0];
        assert_eq!(interface["device_identifier"], DEVICE);
        assert_eq!(interface["available"], true);
        assert_eq!(
            interface["capabilities"]["capture_gain"],
            mode == "unavailable-stream"
        );
        assert_eq!(
            interface["audio"]["playback_channels"],
            if mode == "mono" { 1 } else { 2 }
        );

        if mode == "mono" {
            let selector = |device| json!({"manual":{"backend":"alsa","device_identifier":device}});
            let missing = send("POST", collection, None, Some(&selector("hw:19,0")));
            assert_eq!(missing.code, 503, "{}", missing.body);
            let opened = send("POST", collection, None, Some(&selector("hw:1,0")));
            assert_eq!(opened.code, 201, "{}", opened.body);
            assert_eq!(opened.body["interface"]["audio"]["capture_index"], 2);
            assert_eq!(opened.body["interface"]["audio"]["playback_index"], 3);
            assert_eq!(opened.body["interface"]["capabilities"]["ptt"], false);
            let closed = send(
                "DELETE",
                &opened.headers["location"],
                Some(&opened.headers["etag"]),
                None,
            );
            assert_eq!(closed.code, 204, "{}", closed.body);
        }
        if mode == "unavailable-stream" {
            let selection = json!({"interface_id":interface["id"], "preset":"standard_usb"});
            for _ in 0..2 {
                let failed = send("POST", collection, None, Some(&selection));
                assert_eq!(failed.code, 503, "{}", failed.body);
                assert!(!failed.headers.contains_key("location"));
            }
            let settled = send("GET", collection, None, None);
            assert_eq!(settled.body["interfaces"][0]["available"], true);
        }
        assert_eq!(
            client.get(PORTS).body["configuration"]["members"],
            json!([])
        );
        process.signal("-TERM");
        wait_stopped(&mut process);
    }
}

fn review_serial(
    document: &Path,
    address: std::net::SocketAddr,
    client: &Client<'_>,
    send: impl Fn(&str, &str, Option<&str>, Option<&Value>) -> Reply,
) {
    let device = std::env::var("RPTADV_TEST_SERIAL_DEVICE").expect("isolated SA818 UART required");
    crate::host::Host::fixture_commissioning_serial_claims(&device);
    let mut process = managed_asl::start(document);
    managed_asl::wait_service(client, address, &mut process);
    let root = send("GET", "/api/v1/", None, None);
    let collection = root.body["_links"]["rpt:commissioning"]["href"]
        .as_str()
        .unwrap();
    let inventory = send("GET", collection, None, None);
    assert_eq!(inventory.code, 200, "{}", inventory.body);
    let interface = inventory.body["interfaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["device_identifier"] == DEVICE)
        .unwrap();
    let selection = json!({"interface_id":interface["id"], "preset":"standard_usb"});
    let open = || {
        let opened = send("POST", collection, None, Some(&selection));
        assert_eq!(opened.code, 201, "{}", opened.body);
        assert_eq!(opened.body["sa818_devices"], json!([device]));
        opened
    };

    let opened = open();
    let session = &opened.headers["location"];
    let post = |previous: &Reply, command: Value| {
        let next = send(
            "POST",
            session,
            Some(&previous.headers["etag"]),
            Some(&command),
        );
        assert_eq!(next.code, 200, "{command}: {}", next.body);
        next
    };
    let read = json!({"action":"read_sa818","device":device});
    let denied =
        expect_sa818_uart_admission(&send, session, &opened.headers["etag"], &device, &read);
    let confirmed = post(&denied, read.clone());
    assert_eq!(confirmed.body["sa818_read_status"], "verified");
    assert_eq!(confirmed.body["sa818_readback"]["rx_hz"], 446_125_000);
    assert_eq!(confirmed.body["sa818_readback"]["squelch"], 4);
    let used = post(&confirmed, json!({"action":"use_sa818","device":device}));
    assert_eq!(used.body["sa818_channel"], confirmed.body["sa818_readback"]);
    let channel = json!({
        "device":device, "rx_hz":446_150_000, "offset_hz":0,
        "bandwidth":"narrow", "squelch":5, "tx_tone":"0000", "rx_tone":"0000"
    });
    let programmed = post(&used, json!({"action":"program_sa818","channel":channel}));
    assert_eq!(programmed.body["sa818_channel"], channel);
    let noise = json!({"action":"measure","kind":"noise"});
    let failed_monitor = send(
        "POST",
        session,
        Some(&programmed.headers["etag"]),
        Some(&noise),
    );
    assert_eq!(failed_monitor.code, 503, "{}", failed_monitor.body);
    let idle = send("GET", session, None, None);
    assert_eq!(idle.code, 200, "{}", idle.body);
    assert_eq!(idle.headers["etag"], programmed.headers["etag"]);
    assert_eq!(idle.body["observations"]["ptt_requested"], false);
    let restored = post(&idle, read.clone());
    assert_eq!(restored.body["sa818_read_status"], "verified");
    assert_eq!(restored.body["sa818_readback"], channel);

    let monitor = post(&restored, noise);
    assert_eq!(monitor.body["result"]["kind"], "noise");
    let hardware_cos = post(&monitor, json!({"action":"measure","kind":"cos"}));
    assert_eq!(hardware_cos.body["result"]["kind"], "cos");
    let dsp_squelch = post(&hardware_cos, json!({"action":"measure","kind":"squelch"}));
    assert_eq!(dsp_squelch.body["result"]["kind"], "squelch");
    let cancelled = send("DELETE", session, Some(&dsp_squelch.headers["etag"]), None);
    assert_eq!(cancelled.code, 204, "{}", cancelled.body);

    let reopened = open();
    let session = &reopened.headers["location"];
    let verified = send(
        "POST",
        session,
        Some(&reopened.headers["etag"]),
        Some(&read),
    );
    assert_eq!(verified.code, 200, "{}", verified.body);
    assert_eq!(verified.body["sa818_read_status"], "verified");
    assert_eq!(verified.body["sa818_readback"], channel);
    let cancelled = send("DELETE", session, Some(&verified.headers["etag"]), None);
    assert_eq!(cancelled.code, 204, "{}", cancelled.body);
    assert_eq!(
        client.get(PORTS).body["configuration"]["members"],
        json!([])
    );
    process.signal("-TERM");
    wait_stopped(&mut process);
}

struct FixtureUartExclusive<'a>(&'a std::fs::File);

impl Drop for FixtureUartExclusive<'_> {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: the fixture owns the terminal descriptor until after this guard drops.
        unsafe { libc::ioctl(self.0.as_raw_fd(), libc::TIOCNXCL) };
    }
}

struct FixtureUartPermissions<'a>(&'a std::fs::File, fs::Permissions);

impl Drop for FixtureUartPermissions<'_> {
    fn drop(&mut self) {
        let _ = self.0.set_permissions(self.1.clone());
    }
}

fn expect_sa818_uart_admission(
    send: &impl Fn(&str, &str, Option<&str>, Option<&Value>) -> Reply,
    session: &str,
    initial_tag: &str,
    device: &str,
    read: &Value,
) -> Reply {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let serial = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(device)
        .unwrap();

    // SAFETY: the test owns the newly allocated PTY and retains this descriptor.
    assert_eq!(
        unsafe { libc::ioctl(serial.as_raw_fd(), libc::TIOCEXCL) },
        0
    );
    let exclusive = FixtureUartExclusive(&serial);
    let busy = send("POST", session, Some(initial_tag), Some(read));
    assert_eq!(busy.code, 409, "{}", busy.body);
    drop(exclusive);

    let permissions = FixtureUartPermissions(&serial, serial.metadata().unwrap().permissions());
    serial
        .set_permissions(fs::Permissions::from_mode(0o000))
        .unwrap();
    let denied = send("POST", session, Some(initial_tag), Some(read));
    drop(permissions);
    assert_eq!(denied.code, 200, "{}", denied.body);
    assert_eq!(denied.body["sa818_read_status"], "unavailable");
    assert!(denied.body["sa818_readback"].is_null());
    denied
}

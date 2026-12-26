//! Managed direct EchoLink through the foreground, isolated directory and direct UDP peer.
use super::*;
use std::net::UdpSocket;
use std::os::unix::fs::MetadataExt;

fn local_pair() -> (UdpSocket, UdpSocket) {
    for _ in 0..32 {
        let audio = UdpSocket::bind("127.0.0.1:0").unwrap();
        if let Some(port) = audio.local_addr().unwrap().port().checked_add(1) {
            if let Ok(control) = UdpSocket::bind(("127.0.0.1", port)) {
                return (audio, control);
            }
        }
    }
    panic!("no adjacent ephemeral UDP pair");
}

fn wait_marker(directory: &Path, name: &str, fixture: &mut Foreground) {
    let deadline = Instant::now() + Duration::from_secs(12);
    while !directory.join(name).is_file() {
        fixture.running(deadline);
    }
}

pub(in super::super) fn activation(scenario: &PairedScenario<'_>) {
    let parent =
        std::env::var_os("RPTADV_TEST_PARENT_NETNS").expect("outer net namespace identity");
    let here = fs::read_link("/proc/self/ns/net").unwrap();
    assert!(
        parent
            .to_str()
            .is_some_and(|id| id.starts_with("net:[") && id.ends_with(']'))
    );
    assert_ne!(here.as_os_str(), parent.as_os_str());
    let interfaces = fs::read_to_string("/proc/net/dev").unwrap();
    assert_eq!(
        interfaces
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(name, _)| name.trim())
            .collect::<Vec<_>>(),
        ["lo"]
    );

    let (audio, control) = local_pair();
    let audio_port = audio.local_addr().unwrap().port();
    let events = scenario.client.pki.join("direct-echo-events");
    fs::create_dir(&events).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/managed_direct_echo.py");
    let mut peer = Foreground(
        Command::new("python3")
            .args(["-E", "-B"])
            .arg(script)
            .arg(&events)
            .arg(audio_port.to_string())
            .spawn()
            .unwrap(),
    );
    wait_marker(&events, "ready", &mut peer);

    let (provision, address) = provisioning(scenario);
    let document = scenario.client.pki.join("managed-direct-echo.json");
    fs::write(&document, serde_json::to_vec(&provision).unwrap()).unwrap();
    fs::set_permissions(&document, fs::Permissions::from_mode(0o600)).unwrap();
    let client = Client {
        pki: scenario.client.pki,
        port: address.port(),
        proxy: None,
    };
    let mut process = managed_asl::start(&document);
    managed_asl::wait_service(&client, address, &mut process);
    let port = port(&client);
    let station = port.trim_end_matches('/').rsplit('/').next().unwrap();
    let accounts = format!("{port}protocols/echolink/");
    put(
        &client,
        &format!("{port}interface/"),
        json!({"audio":{"device_identifier":"3-1"}}),
    );
    put(
        &client,
        &format!("{port}tx/signaling/"),
        json!({"ptt":{"source":"radio_interface_gpio"}}),
    );
    put(
        &client,
        &format!("{SITE_PATH}protocol-defaults/echolink/"),
        json!({
            "enabled":true, "transport":"direct", "directory_servers":["127.0.0.3"],
            "bind_address":"127.0.0.1", "audio_port":audio_port,
            "timing":{"directory_refresh_ms":500}
        }),
    );
    drop((audio, control));
    let enable = json!({"name":"Radio","inherit_from":"site","enabled":true});
    let result = edit(&client, "PUT", &port, json!({"configuration":enable}));
    managed_asl::confirmed(
        &client,
        result.body["desired_revision"].as_str().unwrap(),
        station,
    );
    assert!(
        client.get(&accounts).body["_links"]["item"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        !events.join("contact").exists(),
        "site defaults opened an Echo account"
    );
    let audio = UdpSocket::bind(("127.0.0.1", audio_port)).unwrap();
    let control = UdpSocket::bind(("127.0.0.1", audio_port + 1)).unwrap();
    let attach = client.edit(
        "POST",
        &accounts,
        Some(&json!({"configuration":{
            "enabled":false, "callsign":"K1ABC-R", "node_number":716701,
            "credentials":{"password":"fixture-writeonly"}
        }})),
    );
    assert_eq!(attach.code, 201);
    client.ready();
    let account = &attach.headers["location"];
    let public = client.get(account);
    assert_eq!(public.code, 200);
    assert_eq!(public.body["configuration"]["enabled"], false);
    assert!(!public.body.to_string().contains("fixture-writeonly"));
    assert!(
        !events.join("contact").exists(),
        "disabled EchoLink service contacted the directory on an enabled radio"
    );

    put(
        &client,
        &port,
        json!({"name":"Radio","inherit_from":"site","enabled":false}),
    );
    // The same account must register on both boots using the credential saved while dormant.
    edit(
        &client,
        "PATCH",
        account,
        json!([{"op":"replace","path":"/configuration/enabled","value":true}]),
    );
    assert!(
        !events.join("contact").exists(),
        "disabled radio opened an Echo account"
    );
    drop((audio, control));
    let accepted = client.edit("PUT", &port, Some(&json!({"configuration":enable})));
    if accepted.code != 202 {
        process.signal("-TERM");
        wait_stopped(&mut process);
    }
    assert_eq!(
        accepted.code, 202,
        "explicit managed direct EchoLink activation"
    );
    let revision = accepted.body["desired_revision"].as_str().unwrap();
    let store = WorkingFiles::open(&scenario.fixture.0).unwrap();
    let status = account.replacen("/configuration/", "/status/", 1);
    let mut live_registration = true;
    // The root fixture observes the isolated PID 1 worker as the station user cannot.
    let proof_dir = std::path::PathBuf::from(
        std::env::var_os("RPTADV_TEST_ECHO_WORKER_PROOF_DIR")
            .expect("required signed EchoLink worker proof directory"),
    );
    let proof_directory = fs::symlink_metadata(&proof_dir).unwrap();
    assert!(proof_directory.is_dir() && proof_directory.uid() == 0);
    assert_eq!(proof_directory.mode() & 0o022, 0);
    let mut previous_worker = None;
    for boot in 1..=2 {
        if boot == 2 {
            process = managed_asl::start(&document);
            managed_asl::wait_service(&client, address, &mut process);
        }
        managed_asl::confirmed(&client, revision, station);
        wait_marker(&events, &format!("fresh-{boot}"), &mut peer);
        live_registration &= live_status::wait_for(&client, &status, |doc| {
            let account = &doc["status"]["registration"];
            account["state"] == "online" && account["registered"] == true
        });
        let maps = fs::read_to_string(format!("/proc/{}/maps", process.0.id())).unwrap();
        assert!(
            !maps.contains("/librptadv_echolink.so"),
            "legacy EchoLink transport is still mapped in the controller"
        );
        let outcome = operation_outcome(
            &client,
            station,
            json!({"action":"connect", "mode":"transceive", "parameter":"3123456"}),
        );
        assert_eq!(outcome, "admitted");
        if boot == 1 {
            wait_marker(&events, "answer-pending", &mut peer);
            let peers = format!(
                "{}peers/?offset=0&limit=1",
                port.replacen("/configuration/", "/status/", 1)
            );
            let pending = |paused: bool| {
                assert!(live_status::wait_for(&client, &status, |doc| {
                    let registration = &doc["status"]["registration"];
                    registration["state"] == "online"
                        && registration["registered"] == true
                        && registration["permanent_links_paused"] == paused
                }));
                let response = client.get(&peers);
                assert_eq!(response.code, 200);
                assert_eq!(response.body["_embedded"]["item"], json!([]));
                assert!(!events.join("pcm-1").exists());
            };
            let submit = |expected: &str, action: &str| {
                operation(
                    &client,
                    json!({"submitted":true, "targets":[station],
                    "expected_active_revision":expected, "action":{"action":action, "link_type":"echolink"}}),
                )
            };
            pending(false);
            let previous = result.body["desired_revision"].as_str().unwrap();
            assert_ne!(previous, revision);
            assert_eq!(submit(previous, "pause_permanent_links").code, 409);
            pending(false);
            // A management edit must complete while the temporary call still
            // waits for its first answer. Restore the original state before reply.
            for (action, paused) in [
                ("pause_permanent_links", true),
                ("resume_permanent_links", false),
            ] {
                let reply = submit(revision, action);
                assert!((200..300).contains(&reply.code));
                assert_eq!(reply.body["receipt"]["state"], "completed");
                assert_eq!(
                    reply.body["receipt"]["outcomes"],
                    json!([{"target":station, "outcome":"admitted"}])
                );
                pending(paused);
            }
            fs::write(events.join("answer-ready"), []).unwrap();
        }
        wait_marker(&events, &format!("pcm-{boot}"), &mut peer);
        if boot == 1 {
            eprintln!("ECHO_GUEST_CONTROL_OK held=1 stale=409 pause=1 resume=1 answered=1");
        }
        let proof_name = format!("boot-{boot}");
        wait_marker(&proof_dir, &proof_name, &mut process);
        let proof = proof_dir.join(proof_name);
        let meta = fs::symlink_metadata(&proof).unwrap();
        assert!(meta.is_file() && meta.uid() == 0);
        assert_eq!(meta.mode() & 0o022, 0);
        let worker: u32 = fs::read_to_string(proof).unwrap().trim().parse().unwrap();
        assert!(worker > 1 && worker != process.0.id());
        assert_ne!(previous_worker.replace(worker), Some(worker));
        process.signal("-TERM");
        wait_stopped(&mut process);
        if boot == 1 {
            wait_marker(&events, "logout-1", &mut peer);
        }
        assert!(store.try_writer_lease().is_ok());
        let audio = UdpSocket::bind(("127.0.0.1", audio_port)).unwrap();
        let control = UdpSocket::bind(("127.0.0.1", audio_port + 1)).unwrap();
        drop((audio, control));
    }
    wait_stopped(&mut peer);
    assert!(events.join("logout-2").exists());
    assert!(
        live_registration,
        "HAL must report actual EchoLink directory registration on both boots"
    );
}

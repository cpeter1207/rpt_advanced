use super::*;
use std::io::Cursor;

fn request(verb: &str, path: &str, extra: &str, body: &str) -> Vec<u8> {
    format!("{verb} {ROOT}{path} HTTP/1.1\r\nHost: localhost:8445\r\nX-Rpt-Advanced-Oidc-Issuer: https://example.invalid\r\nX-Rpt-Advanced-Oidc-Subject: sub\r\nX-Rpt-Advanced-Linux-Username: user+uuid\r\n{extra}Content-Length: {}\r\n\r\n{body}",body.len()).into_bytes()
}

#[test]
fn proxy_request_is_bounded_unambiguous_and_has_no_token_or_delegation_bypass() {
    let (identity, ordinary) = read_request(&mut Cursor::new(request("GET", "", "", ""))).unwrap();
    assert_eq!(identity.principal, "user+uuid");
    assert_eq!(ordinary.path, "");
    let (_, edit) = read_request(&mut Cursor::new(request(
        "PUT",
        "backup-schedule/",
        "Content-Type: application/hal+json\r\nIf-Match: \"tag\"\r\n",
        "{}",
    )))
    .unwrap();
    assert_eq!(edit.etag.as_deref(), Some("\"tag\""));
    let (_, edit) = read_request(&mut Cursor::new(request(
        "PATCH",
        "backup-schedule/",
        "Content-Type: application/json-patch+json\r\n",
        "[]",
    )))
    .unwrap();
    assert_eq!(edit.body, json!([]));
    for (extra, body) in [
        ("Authorization: Bearer fake\r\n", ""),
        ("Content-Length: 0\r\n", ""),
        ("Transfer-Encoding: chunked\r\n", ""),
        ("X-Rpt-Advanced-Oidc-Subject: two\r\n", ""),
        ("", "no body allowed"),
    ] {
        assert!(read_request(&mut Cursor::new(request("GET", "", extra, body))).is_err());
    }
    for body in ["{\"key\":0,\"key\":1}", "{", &"a".repeat(65537)] {
        assert!(
            read_request(&mut Cursor::new(request(
                "PUT",
                "",
                "Content-Type: application/hal+json\r\n",
                body
            )))
            .is_err()
        )
    }
}
#[test]
fn the_broker_receives_only_read_only_identity_fields() {
    let (identity, _) = read_request(&mut Cursor::new(request("GET", "", "", ""))).unwrap();
    let response = |id: &Identity, reply: Value| {
        let (mut server, client) = UnixStream::pair().unwrap();
        let task = std::thread::spawn(move || {
            let data: Value = serde_json::from_reader(&mut server).unwrap();
            assert_eq!(
                data,
                json!({"op":"authorize","issuer":"https://example.invalid","subject":"sub","principal":"user+uuid"})
            );
            server.write_all(reply.to_string().as_bytes()).unwrap();
        });
        let result = authorize(client, id);
        task.join().unwrap();
        result
    };
    assert_eq!(
        response(&identity, json!({"error":"protected"})),
        Err("forbidden")
    );
    assert_eq!(
        response(&identity, json!({"error":"unavailable"})),
        Err("unavailable")
    );
    let user = Uuid::new_v4();
    assert_eq!(
        response(&identity, json!({"result":{"account_id":user}})),
        Ok(user)
    );
}
#[test]
fn only_the_pinned_proxy_can_discover_the_independent_service() {
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Stdio};
    let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
    fs::create_dir(&root).unwrap();
    let issued = Command::new("sh")
        .arg("tests/https-pki.sh")
        .arg(&root)
        .output()
        .unwrap();
    assert!(
        issued.status.success(),
        "{}",
        String::from_utf8_lossy(&issued.stderr)
    );
    assert_eq!(serve(&root.join("nonexistent"), &root, 0), Err("storage"));
    let endpoint = Endpoint::load(&root).unwrap();
    let address = root.join("accounts.sock");
    let accounts = UnixListener::bind(&address).unwrap();
    let local = Local {
        accounts: address.to_str().unwrap(),
        socket: "unused",
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let stop = listener.try_clone().unwrap();
    let port = listener.local_addr().unwrap().to_string();
    let guard = std::thread::spawn(move || {
        struct Grant(UnixListener);
        let peer = Grant(accounts);
        peer.0.set_nonblocking(true).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < until {
            if let Ok((mut stream, _)) = peer.0.accept() {
                let data: Value = serde_json::from_reader(&mut stream).unwrap();
                assert_eq!(data["op"], "authorize");
                stream
                    .write_all(
                        json!({"result":{"account_id":Uuid::new_v4()}})
                            .to_string()
                            .as_bytes(),
                    )
                    .unwrap();
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("authenticated request never arrived")
    });
    std::thread::scope(|scope| {
        let server = scope.spawn(|| serve_on(listener, &root, endpoint, &local));
        let results = ["", "expired", "wrong", "stranger", "cli", "nginx"].map(|client| {
            let mut cmd = Command::new("timeout");
            cmd.current_dir(&root).args([
                "8",
                "openssl",
                "s_client",
                "-quiet",
                "-ignore_unexpected_eof",
                "-connect",
                &port,
                "-verify_return_error",
                "-verify_hostname",
                "localhost",
                "-CAfile",
                "backend.pem",
            ]);
            if !client.is_empty() {
                cmd.args([
                    "-cert",
                    &format!("{client}.pem"),
                    "-key",
                    &format!("{client}.key"),
                ]);
            }
            let mut proc = cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            proc.stdin
                .take()
                .unwrap()
                .write_all(&request("GET", "", "", ""))
                .unwrap();
            let output = proc.wait_with_output().unwrap();
            output.stdout.starts_with(b"HTTP/1.1 200 ")
                && String::from_utf8_lossy(&output.stdout).contains("rpt:operations")
        });
        rustix::net::shutdown(&stop, rustix::net::Shutdown::Both).unwrap();
        assert_eq!(server.join().unwrap(), Err(DOWN));
        assert_eq!(results, [false, false, false, false, false, true]);
    });
    guard.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn unavailable_malformed_and_oversize_inputs_are_value_free() {
    for data in [
        vec![],
        b"\r\n\r\n".to_vec(),
        request("DELETE", "", "", ""),
        request("PATCH", "", "", "[]"),
        request("GET", "", "If-None-Match: *\r\nIf-Match: stale\r\n", ""),
    ] {
        assert!(read_request(&mut Cursor::new(data)).is_err());
    }
    let (_, create) = read_request(&mut Cursor::new(request(
        "PUT",
        "",
        "Content-Type: application/hal+json\r\nIf-None-Match: *\r\n",
        "{}",
    )))
    .unwrap();
    assert!(create.create);
    assert!(write_reply(&mut [0; 1][..], Reply::error(BAD), false).is_err());
    let mut v = vec![];
    write_reply(&mut v, Reply::error("invalid"), true).unwrap();
    assert!(
        String::from_utf8(v)
            .unwrap()
            .contains("application/vnd.oai.openapi+json")
    );
    let err = decode::decode_value(b"{").unwrap_err();
    assert!(err.to_string().contains("line"));
    let (server, client) = UnixStream::pair().unwrap();
    drop(server);
    let (identity, _) = read_request(&mut Cursor::new(request("GET", "", "", ""))).unwrap();
    assert_eq!(authorize(client, &identity), Err(DOWN));
    let (mut server, client) = UnixStream::pair().unwrap();
    server.write_all(b"too big").unwrap();
    server.shutdown(Shutdown::Write).unwrap();
    assert_eq!(exchange(client, json!({}), 3, DEFAULT_IO), Err(DOWN));
}

#[test]
fn slow_package_reads_leave_other_services_and_writes_on_the_normal_budget() {
    assert_eq!(read_budget(&Call::Packages), Duration::from_secs(30));
    for call in [
        Call::Backups,
        Call::Destination,
        Call::Receipt { id: Uuid::nil() },
    ] {
        assert_eq!(read_budget(&call), Duration::from_secs(6));
    }
    let (mut server, client) = UnixStream::pair().unwrap();
    let witness = client.try_clone().unwrap();
    server.write_all(b"[]").unwrap();
    server.shutdown(Shutdown::Write).unwrap();
    let wait = read_budget(&Call::Packages);
    assert_eq!(exchange(client, json!({}), 2, wait), Ok(json!([])));
    assert_eq!(witness.read_timeout().unwrap(), Some(wait));
    assert_eq!(witness.write_timeout().unwrap(), Some(DEFAULT_IO));
}

#[test]
fn package_scan_is_exclusive_and_other_reads_bypass_the_guard() {
    let client = Local {
        accounts: "unused",
        socket: "",
    };
    let gate = std::sync::Mutex::new(());
    let first = gate.lock().unwrap();
    assert_eq!(client.query_with_gate(Call::Packages, &gate), Err("busy"));
    assert_eq!(client.query_with_gate(Call::Destination, &gate), Err(DOWN));
    drop(first);
    assert_eq!(client.query_with_gate(Call::Packages, &gate), Err(DOWN));
    assert!(gate.try_lock().is_ok());
}

#[test]
fn worker_query_reads_only_bounded_results() {
    let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let service = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let client = Local {
        socket: path.to_str().unwrap(),
        accounts: "unused",
    };
    let server = std::thread::spawn(move || {
        for reply in [
            json!({"result":[1]}),
            json!({"error":"busy"}),
            json!({"error":"missing"}),
            json!({"error":"unknown_receipt"}),
            json!({}),
        ] {
            let (mut stream, _) = service.accept().unwrap();
            let body: Value = serde_json::from_reader(&mut stream).unwrap();
            assert_eq!(body["op"], "packages");
            stream.write_all(reply.to_string().as_bytes()).unwrap();
        }
        let _ = service.accept().unwrap();
    });
    assert_eq!(client.query(Call::Packages), Ok(json!([1])));
    assert_eq!(client.query(Call::Packages), Err("busy"));
    assert_eq!(client.query(Call::Packages), Err("missing"));
    assert_eq!(
        client.query(Call::Packages).unwrap()["state"],
        "indeterminate"
    );
    assert_eq!(client.query(Call::Packages), Err(DOWN));
    assert_eq!(client.query(Call::Packages), Err(DOWN));
    server.join().unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn startup_waits_for_the_dispatch_lease_before_rotating_the_ledger() {
    let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
    fs::create_dir(&root).unwrap();
    let held = worker::lock(&root).unwrap();
    assert_eq!(begin_invocation(&root, 1), Err("busy"));
    assert!(!root.join("ledger.json").exists());
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        drop(held);
    });
    begin_invocation(&root, 60).unwrap();
    release.join().unwrap();
    assert!(root.join("ledger.json").is_file());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn wifi_scans_use_the_worker_network_deadline() {
    assert_eq!(
        read_budget(&Call::Network {
            request: Value::Null
        }),
        Duration::from_secs(45)
    );
}

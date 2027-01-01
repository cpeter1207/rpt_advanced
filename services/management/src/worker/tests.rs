use super::*;
use std::cell::Cell;
use std::os::unix::net::UnixStream;

#[test]
fn only_the_dedicated_uid_and_typed_request_can_reach_workers() {
    let (mut client, mut server) = UnixStream::pair().unwrap();
    let uid = rustix::process::getuid().as_raw();
    assert!(peer(&server, uid + 1).is_err());
    peer(&server, uid).unwrap();
    client.write_all(br#"{"op":"run","id":"d8f28835-2970-4972-8609-9a31b7e343c4","task":{"manual":{"action":"restart_controller","unit":"invalid"}}}"#).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    assert!(receive(&mut server).is_err());
}

#[test]
fn durable_worker_receipt_precedes_execution_and_survives_disconnect() {
    let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
    std::fs::create_dir(&root).unwrap();
    let id = Uuid::new_v4();
    let request = || Call::Run {
        id,
        task: Task::Manual(Action::RestartController {}),
    };
    let sent = Cell::new(0);
    let mut ack = |v: &Value| {
        assert!(root.join("job.json").exists());
        assert_eq!(v["state"], "running");
        sent.set(sent.get() + 1);
    };
    let real = |_, _: &Task| panic!("must not start the same job twice");
    handle(&root, request(), &mut ack, |r, _| {
        assert_eq!(sent.get(), 1);
        assert_eq!(r, id);
        let mut running = None;
        handle(
            &root,
            Call::Receipt { id },
            |reply| running = Some(reply.clone()),
            real,
        )
        .unwrap();
        assert_eq!(running.unwrap()["state"], "running");
        Ok(json!({"invocation_id":"new"}))
    })
    .unwrap();
    for request in [request(), Call::Receipt { id }] {
        let mut done = None;
        handle(&root, request, |reply| done = Some(reply.clone()), real).unwrap();
        assert_eq!(done.unwrap()["state"], "succeeded");
    }
    assert_eq!(
        handle(&root, Call::Receipt { id: Uuid::new_v4() }, |_| (), real),
        Err("unknown_receipt")
    );
    assert_eq!(
        handle(
            &root,
            Call::Run {
                id,
                task: Task::Scheduled
            },
            |_| (),
            real
        ),
        Err("frozen")
    );
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn socket_job_answers_before_effects_and_only_fixed_tasks_can_run() {
    let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
    std::fs::create_dir(&root).unwrap();
    let call = |request: Call| {
        let (mut client, server) = UnixStream::pair().unwrap();
        serde_json::to_writer(&mut client, &request).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let _ = service(&root, &root, server.try_clone().unwrap(), server);
        serde_json::from_reader::<_, Value>(&mut client).unwrap()
    };
    assert_eq!(
        call(Call::Receipt { id: Uuid::new_v4() })["error"],
        "unknown_receipt"
    );
    assert!(call(Call::Packages)["error"].is_string());
    assert!(call(Call::Backups)["error"].is_string());
    assert!(call(Call::Destination)["result"]["configuration"].is_object());
    for task in [
        Task::Manual(Action::RestoreBackup {
            backup_id: Uuid::new_v4(),
            destination_id: Uuid::new_v4(),
        }),
        Task::Manual(Action::UpgradePackage {
            package_id: "bad".into(),
            candidate_version: "0".into(),
        }),
        Task::Manual(Action::RefreshPackages {}),
        Task::Manual(Action::RollbackPackage {
            package_id: "bad".into(),
            candidate_version: "1".into(),
        }),
        Task::Manual(Action::UpgradeAllPackages {}),
        Task::Manual(Action::RebootHost {}),
        Task::Manual(Action::RestartController {}),
        Task::Manual(Action::CreateBackup {}),
        Task::Scheduled,
        Task::Switch(json!({"kind":"local"})),
    ] {
        let success = matches!(task, Task::Switch(_));
        let id = Uuid::new_v4();
        assert_eq!(call(Call::Run { id, task })["result"]["state"], "running");
        assert_eq!(
            call(Call::Receipt { id })["result"]["state"],
            if success { "succeeded" } else { "failed" }
        );
    }
    system::tests::packages();
    assert!(
        call(Call::Packages)["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["package_id"] == "demo:amd64")
    );
    assert!(matches!(
        receive(vec![0; 131073].as_slice()),
        Err("too_large")
    ));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn interrupted_workers_consult_real_evidence_before_accepting_a_different_job() {
    let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
    std::fs::create_dir(&root).unwrap();
    let id = Uuid::new_v4();
    let mut current = Job {
        id,
        task: Task::Manual(Action::RebootHost {}),
        receipt: Value::Null,
    };
    current.finish(Err("reboot_pending"));
    save(&root.join("job.json"), &json!(current)).unwrap();
    let lease = lock(&root).unwrap();
    assert_eq!(
        handle(
            &root,
            Call::Run {
                id: Uuid::new_v4(),
                task: Task::Scheduled
            },
            |_| (),
            execute
        ),
        Err("busy")
    );
    drop(lease);
    handle(
        &root,
        Call::Receipt { id },
        |reply| assert_eq!(reply["state"], "indeterminate"),
        execute,
    )
    .unwrap();
    current.task = Task::Manual(Action::RestoreBackup {
        backup_id: Uuid::new_v4(),
        destination_id: Uuid::new_v4(),
    });
    let path = root.join("restore-result.json");
    save(&path, &json!({"request_id":Uuid::new_v4()})).unwrap();
    assert_eq!(
        current.recover(&root, archive::inventory),
        Err("recovery_required")
    );
    save(&path, &json!({"request_id":id,"rolled_back":true})).unwrap();
    current.finish(current.recover(&root, archive::inventory));
    assert_eq!(current.receipt["error"], "activation_failed");
    save(
        &path,
        &json!({"request_id":id,"rolled_back":false,"error":"store_changed"}),
    )
    .unwrap();
    current.finish(current.recover(&root, archive::inventory));
    assert_eq!(current.receipt["state"], "failed");
    assert_eq!(current.receipt["error"], "store_changed");
    current.task = Task::Switch(json!({"kind":"local"}));
    assert!(current.recover(&root, archive::inventory).is_ok());
    current.task = Task::Switch(json!({"kind":"smb"}));
    assert_eq!(
        current.recover(&root, archive::inventory),
        Err("indeterminate")
    );
    current.task = Task::Scheduled;
    let record = json!({"request_id":id,"revision":"active"});
    assert_eq!(current.recover(&root, || Ok(json!([record]))), Ok(record));
    assert_eq!(
        current.recover(&root, || Ok(json!([]))),
        Err("indeterminate")
    );
    assert!(current.recover(&root, archive::inventory).is_err());
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn poll_during_boot_cannot_finalize_a_restore_awaiting_activation() {
    let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
    std::fs::create_dir(&root).unwrap();
    let id = Uuid::new_v4();
    let request = Call::Run {
        id,
        task: Task::Manual(Action::RestoreBackup {
            backup_id: Uuid::new_v4(),
            destination_id: Uuid::new_v4(),
        }),
    };
    handle(
        &root,
        request,
        |v| assert_eq!(v["state"], "running"),
        |_, _| {
            save(&root.join("restore.json"), &json!({"request_id":id})).unwrap();
            Err("stop_failed")
        },
    )
    .unwrap();
    handle(
        &root,
        Call::Receipt { id },
        |v| {
            assert_eq!(v["state"], "running");
            assert_eq!(v["detail"], "recovery_pending");
        },
        execute,
    )
    .unwrap();
    assert_eq!(
        handle(
            &root,
            Call::Run {
                id: Uuid::new_v4(),
                task: Task::Scheduled
            },
            |_| (),
            execute
        ),
        Err("busy")
    );
    save(
        &root.join("restore-result.json"),
        &json!({"request_id":id,"rolled_back":false}),
    )
    .unwrap();
    let orphan = root.join("orphan");
    std::fs::create_dir(&orphan).unwrap();
    save(&orphan.join("restore.json"), &json!({"request_id":id})).unwrap();
    assert_eq!(
        handle(
            &orphan,
            Call::Run {
                id: Uuid::new_v4(),
                task: Task::Scheduled
            },
            |_| (),
            execute
        ),
        Err("busy")
    );
    std::fs::remove_file(root.join("restore.json")).unwrap();
    handle(
        &root,
        Call::Receipt { id },
        |v| assert_eq!(v["state"], "succeeded"),
        execute,
    )
    .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn log_inventory_bypasses_job_admission() {
    let mut result = Value::Null;
    handle(
        Path::new("/"),
        Call::Logs {
            path: String::new(),
        },
        |value| result = value.clone(),
        |_, _| panic!("unexpected job"),
    )
    .unwrap();
    assert!(result["entries"].is_array());
}

#[test]
fn service_inventory_and_actions_use_the_same_authenticated_worker() {
    use crate::api::{Identity, Ledger, Request, Services};

    struct Host(std::path::PathBuf);
    impl Services for Host {
        fn authorize(&self, user: &Identity) -> Result<Uuid> {
            if user.principal == "operator" {
                return Ok(Uuid::nil());
            }
            Err("forbidden")
        }

        fn query(&self, call: Call) -> Result<Value> {
            let mut response = Value::Null;
            handle(&self.0, call, |body| response = body.clone(), execute)?;
            Ok(response)
        }
    }

    let host = Host(system::services::tests::fixture());
    let mut ledger = Ledger::new();
    let request = Request::get("services/");
    let mut user = Identity {
        issuer: "https://example.invalid".into(),
        subject: "user".into(),
        principal: "guest".into(),
    };
    assert_eq!(
        ledger.handle(&host, &user, &request, 0).unwrap_err(),
        "forbidden"
    );
    user.principal = "operator".into();
    let inventory = ledger.handle(&host, &user, &request, 0).unwrap();
    assert_eq!(inventory.body["items"][3]["unit"], "nginx.service");
    let boot = ledger
        .handle(&host, &user, &Request::get("operations/"), 0)
        .unwrap()
        .body["boot_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let target = format!("operations/{boot}/{}/", Uuid::new_v4());
    let restart = |unit: &str| Request {
        method: "PUT".into(),
        path: target.clone(),
        body: json!({"configuration":{"submitted":true,"action":{"action":"service","unit":unit,"operation":"restart"}}}),
        create: true,
        etag: None,
    };
    assert_eq!(
        ledger
            .handle(&host, &user, &restart("*.service"), 1)
            .unwrap_err(),
        "invalid"
    );
    assert_eq!(
        ledger
            .handle(&host, &user, &restart("nginx.service"), 1)
            .unwrap()
            .status,
        202
    );
    ledger.dispatch(&host).unwrap();
    ledger.dispatch(&host).unwrap();
    let job = ledger
        .handle(&host, &user, &Request::get(&target), 2)
        .unwrap();
    assert_eq!(job.body["receipt"]["state"], "succeeded");
    assert_eq!(job.body["receipt"]["result"]["unit"], "nginx.service");
    assert_eq!(job.body["receipt"]["result"]["operation"], "restart");
}

#[test]
fn host_settings_worker_dispatches_only_to_fixture_tools() {
    system::clock::tests::fixture();
    system::network::tests::mock();
    let mut answer = Value::Null;
    for query in [
        Call::Clock,
        Call::Network {
            request: Value::Null,
        },
    ] {
        handle(Path::new("/"), query, |row| answer = row.clone(), execute).unwrap();
    }
    assert!(answer["devices"].is_array());
    let edit = Action::ConfigureClock {
        timezone: "Etc/UTC".to_owned(),
        pool: "".to_owned(),
        ntp: true,
        local_time: None,
    };
    execute(Uuid::new_v4(), &Task::Manual(edit)).unwrap();
}

//! Run the actual CLI against the real TLS coordinator and serialized synthetic radio.
use super::*;
use crate::{abi, host::Host, management::maintenance::Grant};
use rpt_advanced_core::command_language::{Invocation, MaintenanceAction, MixerTarget};
use std::{cell::Cell, ffi::c_void, path::PathBuf};

thread_local! {
    static CANCEL_ON_CLEAR: Cell<Option<Arc<Grant>>> = const { Cell::new(None) };
}

pub(super) fn disconnected_acquisition(
    client: &Client<'_>,
    resource: &str,
    revision: &str,
    coordinator: &Coordinator<NativeRuntime>,
) {
    let port = client.get(resource);
    let collection = client.get(
        port.body["_links"]["rpt:maintenance"]["href"]
            .as_str()
            .unwrap(),
    );
    let lease_id = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
    let lease = collection.body["_links"]["rpt:lease"]["href"]
        .as_str()
        .unwrap()
        .replace("{lease}", &lease_id.to_string());
    let configuration = json!({"configuration":{
        "active":true,"expected_active_revision":revision
    }});
    let (endpoint, mut inbox) = start_review_listener(client.pki);
    let mut curl = Command::new("curl")
        .args([
            "--silent",
            "--noproxy",
            "*",
            "--max-time",
            "8",
            "--http1.1",
            "--request",
            "PUT",
            "--header",
            "Host: localhost",
            "--header",
            "If-None-Match: *",
            "--header",
            "Accept: application/hal+json",
            "--header",
            "Content-Type: application/hal+json",
        ])
        .arg("--cacert")
        .arg(client.pki.join("backend.pem"))
        .arg("--cert")
        .arg(client.pki.join("cli.pem"))
        .arg("--key")
        .arg(client.pki.join("cli.key"))
        .arg("--data-binary")
        .arg(configuration.to_string())
        .arg(format!(
            "https://localhost:{}{lease}",
            endpoint.local_addr().port()
        ))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();

    let mut claimed = None;
    wait_until(|| {
        claimed = inbox.try_recv();
        claimed.is_some()
    });
    let request = claimed.unwrap();
    assert_eq!(request.actor.as_str(), "cli");
    assert_eq!(request.method.as_str(), "PUT");
    assert_eq!(request.target.path(), lease.as_str());
    assert!(request.connection.is_alive());
    // Only the secondary listener and its authenticated connection stop here.
    drop(endpoint);
    assert!(!request.connection.is_alive());
    assert!(!curl.wait().unwrap().success());
    coordinator.fixture_check_disconnected_maintenance_request(&request);
    coordinator.fixture_check_disconnected_commissioning_request(&request);
    assert_eq!(client.get(&lease).code, 404);
}

pub(super) fn cancel_while_clearing(host: &mut Host, grant: Arc<Grant>, blocked: PathBuf) {
    assert!(grant.valid());
    // This synthetic callback accepts the clear and cancels the new lease before returning.
    std::fs::remove_file(blocked).unwrap();
    CANCEL_ON_CLEAR.set(Some(Arc::clone(&grant)));
    let result = host.execute_maintenance(
        Arc::clone(&grant),
        MaintenanceAction::GetMixer(MixerTarget::Receive),
    );
    assert!(CANCEL_ON_CLEAR.take().is_none());
    assert!(!grant.valid());
    assert!(matches!(result, Effect::Rejected));
}

pub(super) unsafe extern "C" fn control(
    context: *mut c_void,
    _: *mut c_void,
    req: *mut abi::rptadv_radio_control_v1,
    _: abi::rptadv_text_sink_v1,
    _: *mut c_void,
) -> i32 {
    // SAFETY: the fixture table and exclusive scalar request outlive this callback.
    let (state, req) = unsafe { (&*context.cast::<Counters>(), &mut *req) };
    if req.operation == 7 {
        req.command.value = 0;
        req.command.flags = 0;
        return 0;
    }
    let event = match req.operation {
        2 => {
            let before = req.command.value;
            match req.command.command {
                abi::URP_AST_COMMAND_GET_MIXER => {
                    let initial = match req.command.target {
                        abi::URP_AST_MIXER_RECEIVE => 317,
                        abi::URP_AST_MIXER_TRANSMIT_A => 442,
                        abi::URP_AST_MIXER_TRANSMIT_B => 999,
                        _ => return -7,
                    };
                    req.command.value = state
                        .maintenance_mixers
                        .lock()
                        .unwrap()
                        .get(&req.command.target)
                        .copied()
                        .unwrap_or(initial);
                }
                abi::URP_AST_COMMAND_SET_MIXER => {
                    state
                        .maintenance_mixers
                        .lock()
                        .unwrap()
                        .insert(req.command.target, before);
                }
                abi::URP_AST_COMMAND_READ_EEPROM => {
                    if let Some(words) = *state.maintenance_eeprom.lock().unwrap() {
                        req.command.eeprom_words = words;
                    } else {
                        req.command.eeprom_words[63] = 925;
                    }
                }
                abi::URP_AST_COMMAND_WRITE_EEPROM => {
                    *state.maintenance_eeprom.lock().unwrap() = Some(req.command.eeprom_words);
                }
                abi::URP_AST_COMMAND_SAVE_TUNING_EEPROM => (),
                abi::URP_AST_COMMAND_SET_TEST_TONE
                | abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT
                | abi::URP_AST_COMMAND_SET_SUBAUDIBLE_OVERRIDE => (),
                _ => return -7,
            };
            (req.command.command, before)
        }
        3 => (100, i64::from(req.keyed)),
        4 if state
            .blocked_manual_clear
            .get()
            .is_some_and(|path| path.exists()) =>
        {
            return -7;
        }
        4 if state.blocked_manual_clear.get().is_some_and(|path| {
            let retiring = path.with_extension("retiring");
            let refused = path.with_extension("refused");
            // Acknowledge the physical refusal and keep refusing until the client releases it.
            refused.exists() || (retiring.exists() && std::fs::rename(retiring, refused).is_ok())
        }) =>
        {
            let mut events = state.maintenance.lock().unwrap();
            if events.last() != Some(&(103, 0)) {
                events.push((103, 0)); // Coalesce retries while the retiring radio refuses clear.
            }
            return -7;
        }
        4 => {
            if let Some(grant) = CANCEL_ON_CLEAR.take() {
                grant.revoke();
            }
            (101, 0)
        }
        _ => return -7,
    };
    state.maintenance.lock().unwrap().push(event);
    0
}
pub(super) fn exercise(
    client: &Client<'_>,
    resource: &str,
    counters: &Counters,
    inspect_retained: impl FnOnce(ResourceId),
    cancel_successor: impl FnOnce(ResourceId, PathBuf),
    inspect_previous_revision: impl Fn(ResourceId),
    (
        admit_previous_generation,
        inspect_previous_generation,
        inspect_storage_rejection,
        inspect_worker_close,
    ): (
        impl FnOnce(ResourceId) -> Invocation,
        impl FnOnce(ResourceId, Invocation),
        impl FnOnce(ResourceId),
        impl FnOnce(ResourceId),
    ),
) {
    let cli = std::env::var_os("RPTADV_TEST_OPERATOR_CLI").expect("compiled operator CLI required");
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let audio = client.get(&format!("{resource}rx/audio/"));
    let collection = audio.body["_links"]["rpt:preview"]["href"]
        .as_str()
        .unwrap();
    let preview = format!("{collection}43b9daa8-00fa-4ad4-9e79-1ef6d7fd5bc2/");
    counters.stage.store(1, Ordering::Release);
    counters.preview_finishes.lock().unwrap().extend([0, 0]);
    let applied = client.send_as(
        "PUT",
        &preview,
        Some(("If-None-Match", "*")),
        Some(&json!({"base_etag":audio.headers["etag"],"configuration":{"input_gain_db":-4}})),
        Some("alice"),
    );
    assert_eq!(applied.code, 201, "{}", applied.body);
    assert_eq!(applied.body["phase"], "applied");

    let blocked = counters
        .blocked_manual_clear
        .get_or_init(|| client.pki.join("blocked-manual-clear"));
    let mut child = Command::new("python3")
        .args(["-c", include_str!("maintenance_session.py")])
        .arg(cli)
        .arg(client.pki)
        .arg(client.port.to_string())
        .arg(resource)
        .arg(blocked)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut boundary = String::new();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    output.read_line(&mut boundary).unwrap();
    assert_eq!(boundary.trim_end(), "preview mixer refused");
    let restored = client.send_as(
        "DELETE",
        &preview,
        Some(("If-Match", &applied.headers["etag"])),
        None,
        Some("alice"),
    );
    assert_eq!(restored.code, 204);
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"restored\n")
        .unwrap();
    boundary.clear();
    output.read_line(&mut boundary).unwrap();
    assert_eq!(boundary.trim_end(), "renew within deadline");
    use crate::management::maintenance::EXPIRE_PENDING_RENEWAL;
    EXPIRE_PENDING_RENEWAL.store(true, Ordering::Release);
    child.stdin.as_mut().unwrap().write_all(b"renew\n").unwrap();
    boundary.clear();
    output.read_line(&mut boundary).unwrap();
    assert!(!EXPIRE_PENDING_RENEWAL.swap(false, Ordering::AcqRel));
    assert_eq!(boundary.trim_end(), "renewal was refused after expiry");
    boundary.clear();
    output.read_line(&mut boundary).unwrap();
    let revoked = boundary
        .trim_end()
        .strip_prefix("manual clear refused ")
        .unwrap();
    inspect_retained(revoked.parse().unwrap());
    counters.maintenance_mixers.lock().unwrap().extend([
        (abi::URP_AST_MIXER_TRANSMIT_A, 1_000),
        (abi::URP_AST_MIXER_TRANSMIT_B, -1),
    ]);
    let opens = fixture::RADIO_OPENS.load(Ordering::Acquire);
    let drops = fixture::RADIO_DROPS.load(Ordering::Acquire);
    let input = child.stdin.as_mut().unwrap();
    input.write_all(b"resume\n").unwrap();
    boundary.clear();
    output.read_line(&mut boundary).unwrap();
    let successor = boundary
        .trim_end()
        .strip_prefix("cancel during clear ")
        .unwrap();
    cancel_successor(successor.parse().unwrap(), blocked.clone());
    input.write_all(b"cancelled\n").unwrap();
    for change in ["rename", "reapply"] {
        boundary.clear();
        output.read_line(&mut boundary).unwrap();
        assert_eq!(boundary.trim_end(), change);
        wait_until(|| {
            counters
                .maintenance
                .lock()
                .unwrap()
                .ends_with(&[(abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT, 1), (101, 0)])
        });
        assert_eq!(fixture::RADIO_OPENS.load(Ordering::Acquire), opens);
        assert_eq!(fixture::RADIO_DROPS.load(Ordering::Acquire), drops);
        input.write_all(b"cleared\n").unwrap();
        if change == "rename" {
            boundary.clear();
            output.read_line(&mut boundary).unwrap();
            let previous = boundary
                .trim_end()
                .strip_prefix("previous revision ")
                .unwrap();
            inspect_previous_revision(previous.parse().unwrap());
            input.write_all(b"rejected\n").unwrap();
        }
    }
    boundary.clear();
    output.read_line(&mut boundary).unwrap();
    let previous = boundary.trim_end().strip_prefix("before reapply ").unwrap();
    let previous = previous.parse().unwrap();
    let intent = admit_previous_generation(previous);
    input.write_all(b"admitted\n").unwrap();
    boundary.clear();
    output.read_line(&mut boundary).unwrap();
    let retired = boundary
        .trim_end()
        .strip_prefix("previous generation ")
        .unwrap();
    assert_eq!(previous, retired.parse::<ResourceId>().unwrap());
    inspect_previous_generation(previous, intent);
    input.write_all(b"retired\n").unwrap();
    boundary.clear();
    output.read_line(&mut boundary).unwrap();
    let lease = boundary.trim_end().strip_prefix("storage fault ").unwrap();
    inspect_storage_rejection(lease.parse().unwrap());
    input.write_all(b"inhibited\n").unwrap();
    boundary.clear();
    output.read_line(&mut boundary).unwrap();
    let lease = boundary.trim_end().strip_prefix("worker close ").unwrap();
    inspect_worker_close(lease.parse().unwrap());
    input.write_all(b"worker closed\n").unwrap();
    std::io::copy(&mut output, &mut std::io::stdout()).unwrap();
    let result = child.wait().unwrap();
    assert!(
        result.success(),
        "actual operator CLI and connected lease requests"
    );
    wait_until(|| {
        counters
            .maintenance
            .lock()
            .unwrap()
            .ends_with(&[(103, 0), (101, 0), (102, 0)])
    });
    assert_eq!(
        *counters.maintenance.lock().unwrap(),
        [
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_READ_EEPROM, 0),
            (abi::URP_AST_COMMAND_SET_TEST_TONE, 1),
            (abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT, 1),
            (abi::URP_AST_COMMAND_SET_SUBAUDIBLE_OVERRIDE, 1),
            (100, 1),
            (100, 0),
            (abi::URP_AST_COMMAND_SET_MIXER, 614),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_WRITE_EEPROM, 0),
            (abi::URP_AST_COMMAND_SAVE_TUNING_EEPROM, 0),
            (abi::URP_AST_COMMAND_READ_EEPROM, 0),
            (101, 0),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT, 1),
            (101, 0),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_GET_MIXER, 0),
            (abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT, 1),
            (101, 0),
            (abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT, 1),
            (101, 0),
            (abi::URP_AST_COMMAND_SET_CTCSS_INHIBIT, 0),
            (101, 0),
            (100, 1),
            (101, 0),
            (100, 1),
            (101, 0),
            (100, 1),
            (101, 0),
            (100, 1),
            (103, 0),
            (101, 0),
            (102, 0),
        ],
        "actual scalar callback sequence, exactly once per admitted operation and clear"
    );
}

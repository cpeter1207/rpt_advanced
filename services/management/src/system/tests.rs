//! Isolated commands and controller credentials for worker and crash recovery tests.
use super::*;

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

thread_local! {
    static ROOT: Sandbox = {
        // Keep room for the full recovery socket name under a per-run TMPDIR.
        let path = std::env::temp_dir().join(Uuid::new_v4().simple().to_string());
        for dir in ["usr/bin", "run", "proc/sys/kernel/random", "var/lib/apt/lists", "var/lib/rpt-advanced-management-jobs"] {
            fs::create_dir_all(path.join(dir)).unwrap();
        }
        Sandbox(path)
    };
}

pub(super) fn root() -> PathBuf {
    ROOT.with(|sandbox| sandbox.0.clone())
}

fn put(name: &str, data: &str) {
    fs::write(root().join(name), data).unwrap()
}

/// Interpret fixture scripts without executing a newly written inode. A
/// concurrent fork can briefly own a writable descriptor and cause ETXTBSY.
pub(super) fn interpret_fixture(cmd: &mut Command) {
    let fake = std::mem::replace(cmd, Command::new("/bin/sh"));
    cmd.arg(fake.get_program());
}

fn program(name: &str, code: &str) {
    put(
        &format!("usr/bin/{name}"),
        &format!(
            r#"set -eu
cd "$(dirname "$0")/../.."
echo '{name}' "$@" >>log
{code}
"#
        ),
    );
}

fn log() -> String {
    fs::read_to_string(root().join("log")).unwrap()
}

const BASE: &str = "demo\tamd64\t1.0\tii \nold\tall\t2\thi \nabsent\tall\t1\trc \nlocal\tamd64\t2\tii \nother\tarm64\t3\tii \n";
const POLICY: &str = "demo:\n  Installed: 1.0\n  Candidate: 1:1.2~rc1-1\nold:\n  Candidate: 3\nother:arm64:\n  Candidate: (none)\nlocal:\n  Candidate: 1\n";
const ID: &str = "demo:amd64";
const NEXT: &str = "1:1.2~rc1-1";
const UPGRADE: &str = "upgrade_package";
const ALL: &str = "upgrade_all_packages";

pub(crate) fn packages() {
    program("dpkg-query", "cat installed");
    program("apt-cache", "cat policy");
    program(
        "dpkg",
        r#"
case "$1" in
  --compare-versions) exec /usr/bin/dpkg "$@";;
  --print-architecture) echo amd64;;
  --audit) if test -f audit; then cat audit; fi;;
  *) exit 1;;
esac"#,
    );
    program(
        "apt-get",
        r#"
test "$DEBIAN_FRONTEND" = noninteractive
case " $* " in
    *" update "*) exit 0 ;;
esac
test -s var/lib/rpt-advanced-management-jobs/system-action.json
if test -f changed; then cp changed installed; fi
"#,
    );
    put("installed", BASE);
    put("policy", POLICY);
}

#[test]
fn package_parameters_are_exact_debian_coordinates() {
    for package in [
        "a:amd64",
        "name",
        "-y:all",
        "lib/f:amd64",
        "pkg:",
        "pkg:all=1",
        "Name:amd64",
        "kitty:i386:all",
        "pkg:-a",
        "pkg:all*",
    ] {
        assert_eq!(
            validate(package, "1.2"),
            Err("invalid_package"),
            "{package}"
        );
    }
    for version in ["", "--force", "2 *", "1\nline", "1/2", "1=3", "2;id"] {
        assert_eq!(validate(ID, version), Err("invalid_package"));
    }
    for package in [
        "rpt-advanced:arm64",
        "libfoo+2.0:amd64",
        "10:all",
        "an:linux-amd64",
    ] {
        validate(package, NEXT).unwrap();
    }
}

#[test]
fn package_inventory_amortizes_cold_policy_reads_without_unbounded_argv() {
    packages();
    let rows = |count| {
        (0..count)
            .map(|i| format!("fixture-{i:04}\tamd64\t1\tii \n"))
            .collect::<String>()
    };
    // No candidate for these installed-only packages; no version subprocess.
    put("policy", "");
    put("installed", &rows(1025));
    assert_eq!(inventory().unwrap().as_array().unwrap().len(), 1025);
    assert_eq!(log().matches("apt-cache ").count(), 1);
    put("log", "");
    put("installed", &rows(4096));
    assert_eq!(inventory().unwrap().as_array().unwrap().len(), 4096);
    let commands = log();
    let scans = commands
        .lines()
        .filter(|line| line.starts_with("apt-cache "))
        .collect::<Vec<_>>();
    assert_eq!(scans.len(), 2);
    assert!(scans.iter().all(|line| line.len() < 65536));
    for (i, id) in scans
        .iter()
        .flat_map(|line| line.split_once(" policy ").unwrap().1.split_whitespace())
        .enumerate()
    {
        assert_eq!(id, format!("fixture-{i:04}:amd64"));
    }
    assert_eq!(commands.matches(":amd64").count(), 4096);

    // A single valid package identifier must fit before apt-cache is spawned.
    let oversized = "a".repeat(65536);
    put("installed", &format!("{oversized}\tamd64\t1\tii \n"));
    assert_eq!(inventory(), Err("package_failure"));
    assert_eq!(log().matches("apt-cache ").count(), 2);
}

#[test]
fn local_read_is_stable_without_package_writes() {
    packages();
    let rows = inventory().unwrap();
    let a = rows.as_array().unwrap();
    assert_eq!(a.len(), 4);
    assert_eq!(a[0]["package_id"], ID);
    assert_eq!(a[0]["candidate_version"], NEXT);
    assert_eq!(a[0]["eligible"], true);
    assert_eq!(a[0]["index_updated_at"], Value::Null);
    assert_eq!(a[1]["eligible"], false);
    assert_eq!(a[2]["held"], true);
    assert_eq!(a[2]["eligible"], false);
    assert_eq!(a[3]["candidate_version"], Value::Null);
    assert_eq!(inventory().unwrap(), rows);
    assert!(!log().contains("apt-get"));
    assert!(log().contains("Dir::Cache::pkgcache="));
    put("var/lib/apt/lists/a_InRelease", "test");
    put("var/lib/apt/lists/b_Release", "test");
    assert!(inventory().unwrap()[0]["index_updated_at"].is_number());
    put("installed", "broken");
    assert!(inventory().is_err());
}

#[test]
fn cache_changes_only_after_scan_and_rollback_requires_a_current_positive_pin() {
    packages();
    let original = cached_inventory().unwrap();
    assert_eq!(cached_inventory().unwrap(), original);
    assert_eq!(log().matches("apt-cache ").count(), 1);
    put(
        "policy",
        "demo:
  Candidate: 1.0
  Version table:
 *** 1.0 100
        100 /var/lib/dpkg/status
     malformed
     0.99 -1
     0.98 500
     0.97 500
other:arm64:
 *** 3 100
     2 500
local:
 *** 2 100
     1 0
old:
 *** 2 100
     1 500
",
    );
    execute(Uuid::new_v4(), "refresh_packages", None).unwrap();
    let rows = cached_inventory().unwrap();
    assert_eq!(rows[0]["rollback_version"], "0.98");
    assert_eq!(rows[2]["rollback_version"], Value::Null);
    assert_eq!(rows[3]["rollback_version"], "2");
    let rollback = "rollback_package";
    assert_eq!(
        execute(Uuid::new_v4(), rollback, Some((ID, "0.97"))),
        Err("candidate_changed")
    );
    put("changed", &BASE.replace("1.0", "0.98"));
    let id = Uuid::new_v4();
    let report = execute(id, rollback, Some((ID, "0.98"))).unwrap();
    assert_eq!(cached_inventory().unwrap()[0]["installed_version"], "0.98");
    assert_eq!(reconcile(id).unwrap(), report);
    assert!(log().contains("--allow-downgrades demo:amd64=0.98"));
}

#[test]
fn individual_upgrade_refreshes_then_uses_exact_candidate_and_confirms_dpkg() {
    packages();
    let request = Uuid::new_v4();
    put("changed", &BASE.replace("1.0", NEXT));
    put("run/reboot-required", "");
    let result = execute(request, UPGRADE, Some((ID, NEXT))).unwrap();
    assert_eq!(result["reboot_required"], true);
    assert_eq!(result["held"], json!(["old:all"]));
    assert_eq!(result["skipped"], json!([]));
    assert_eq!(reconcile(request).unwrap(), result);
    let lines = log();
    let calls = lines
        .lines()
        .filter(|line| line.starts_with("apt-get "))
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains("--error-on=any") && calls[0].contains("update"));
    for word in [
        "install",
        "--only-upgrade",
        "--no-remove",
        "--force-confold",
        "demo:amd64=1:1.2~rc1-1",
    ] {
        assert!(calls[1].contains(word), "{word}");
    }
}

#[test]
fn failures_before_or_during_a_package_transaction_never_replay_it() {
    packages();
    for (id, version, code) in [
        ("old:all", "3", "package_held"),
        ("other:arm64", "3", "candidate_missing"),
        (ID, "2", "candidate_changed"),
        ("missing:all", "1", "package_missing"),
        ("local:amd64", "1", "not_upgradable"),
    ] {
        assert_eq!(
            execute(Uuid::new_v4(), UPGRADE, Some((id, version))),
            Err(code)
        );
    }
    assert!(!log().contains("--only-upgrade"));
    put("audit", "interrupted");
    assert_eq!(execute(Uuid::new_v4(), ALL, None), Err("dpkg_interrupted"));
    put("audit", "");
    for (message, code) in [
        ("E: Could not get lock /x", "package_lock"),
        (
            "E: Unable to acquire the dpkg frontend lock",
            "package_lock",
        ),
        ("E: dpkg was interrupted", "dpkg_interrupted"),
        ("E: Unable to lock directory", "package_lock"),
        ("E: unknown source", "package_failure"),
    ] {
        program("apt-get", &format!("echo '{message}' >&2; exit 100"));
        assert_eq!(execute(Uuid::new_v4(), ALL, None), Err(code));
    }
}

#[test]
fn no_removal_upgrade_records_held_and_skipped_candidates() {
    packages();
    let request = Uuid::new_v4();
    let report = execute(request, ALL, None).unwrap();
    assert_eq!(report["held"], json!(["old:all"]));
    assert_eq!(report["skipped"], json!([ID]));
    assert_eq!(report["reboot_required"], false);
    let calls = log();
    assert!(calls.contains("--with-new-pkgs"));
    assert!(calls.contains("--no-remove"));
    assert_eq!(reconcile(request), Err("indeterminate"));
    assert_eq!(reconcile(Uuid::new_v4()), Err("indeterminate"));
    assert_eq!(log().matches("apt-get ").count(), 2);
    assert_eq!(
        execute(Uuid::new_v4(), UPGRADE, Some((ID, NEXT))),
        Err("package_unchanged")
    );
}

const REV: &str = "3823bda8-5c54-4c2e-96d1-a1a15ff6b09b";
const OLD: &str = "808e4c9c781d46daba9b4162433a1bde";
const NEW: &str = "ae57320219ca49de9feacfa95d957872";
fn ready(revision: &str) {
    put(
        "probe",
        &json!({"status":{"ready":true, "active_revision":revision}}).to_string(),
    );
}

fn controller() {
    program(
        "systemctl",
        r#"
case " $* " in
    *" reboot "*) test -s var/lib/rpt-advanced-management-jobs/system-action.json ;;
    *" restart "*) test -s var/lib/rpt-advanced-management-jobs/system-action.json; cp next invocation ;;
    *" stop "*) echo inactive >state ;;
    *" start "*) cp next invocation ;;
    *"InvocationID"*) cat invocation ;;
    *"ActiveState"*) cat state ;;
    *) exit 1 ;;
esac"#,
    );
    program(
        "rpt-advanced-cli",
        r#"
case " $* " in
    *"rpt-advanced.probe.client-cert"*" get /api/v1/health/ "*) cat probe ;;
    *"rpt-advanced.cli.client-cert"*" get /api/v1/health/ "*) cat health ;;
    *"rpt-advanced.cli.client-cert"*" get /api/v1/status/desired/ "*) cat desired; echo 'ETag: "etag"' >&2 ;;
    *"rpt-advanced.cli.client-cert"*" operation submit - "*) cat >received; cat completion ;;
    *) exit 2 ;;
esac"#,
    );
    put("invocation", OLD);
    put("next", NEW);
    put(
        "health",
        &json!({"status":{"desired_revision":REV,"historical_activation":"pending"}}).to_string(),
    );
    put("desired", &json!({"desired_revision":REV}).to_string());
    put("completion", r#"{"receipt":{"state":"completed"}}"#);
    ready(REV);
}

#[test]
fn station_probe_reports_descriptor_exhaustion() {
    use rustix::process::{Resource::Nofile, Rlimit, getrlimit, setrlimit};
    const CHILD: &str = "RPTADV_PROBE_LIMIT_TEST";
    const CASE: &str = "system::tests::station_probe_reports_descriptor_exhaustion";
    if std::env::var_os(CHILD).is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--test-threads=1"])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    // Confine the process-wide descriptor limit to this child, as in the
    // controller's upload test. Restore it before writing coverage data.
    fs::create_dir_all(root().join("var/lib/rpt-advanced")).unwrap();
    let prior = getrlimit(Nofile);
    setrlimit(
        Nofile,
        Rlimit {
            current: Some(0),
            ..prior
        },
    )
    .unwrap();
    let result = probe::observe();
    setrlimit(Nofile, prior).unwrap();
    assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EMFILE));
}

fn expect(stream: &mut std::os::unix::net::UnixStream, expected: Value) {
    use std::io::Read;
    let mut size = [0; 4];
    stream.read_exact(&mut size).unwrap();
    let length = u32::from_be_bytes(size);
    assert!((1..=1024).contains(&length));
    let mut data = vec![0; length as usize];
    stream.read_exact(&mut data).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&data).unwrap(), expected);
}

fn frame(data: &str) -> Vec<u8> {
    [
        (data.len() as u32).to_be_bytes().as_slice(),
        data.as_bytes(),
    ]
    .concat()
}

#[test]
fn station_probe_does_not_require_https_or_fall_back_to_it() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    controller();
    for name in [
        "etc/rpt-advanced-management",
        "var/lib/rpt-advanced",
        "run/rpt-advanced",
    ] {
        fs::create_dir_all(root().join(name)).unwrap();
    }
    put("etc/rpt-advanced-management/station-probe", "");
    // The old endpoint returns a valid revision throughout. Losing the
    // explicitly selected transport must never authorize the old one.
    assert_eq!(active_revision(), Err(UNAVAILABLE));
    let listener = UnixListener::bind(root().join("run/rpt-advanced/station-probe.sock")).unwrap();
    let hello = frame(r#"{"version":1}"#);
    let revision = Uuid::parse_str(REV).unwrap();
    let live = frame(&json!({"ready":true,"active_revision":revision}).to_string());
    for (negotiation, response, expected) in [
        (frame(r#"{"version":2}"#), None, Err(UNAVAILABLE)),
        (
            frame(r#"{"version":1,"version":1}"#),
            None,
            Err(UNAVAILABLE),
        ),
        (vec![0, 0, 0, 0], None, Err(UNAVAILABLE)),
        (vec![0, 0, 4, 1], None, Err(UNAVAILABLE)),
        (hello.clone(), Some(vec![0, 0, 0, 5, 1]), Err(UNAVAILABLE)),
        (
            hello.clone(),
            Some(frame(r#"{"ready":false,"active_revision":null}"#)),
            Err(UNAVAILABLE),
        ),
        (
            hello.clone(),
            Some(frame(r#"{"ready":true,"active_revision":null}"#)),
            Err(UNAVAILABLE),
        ),
        (
            hello.clone(),
            Some(frame(
                &json!({"ready":false,"active_revision":revision}).to_string(),
            )),
            Err(UNAVAILABLE),
        ),
        (
            hello.clone(),
            Some(frame(
                &json!({"ready":true,"active_revision":Uuid::nil()}).to_string(),
            )),
            Err(UNAVAILABLE),
        ),
        (
            hello.clone(),
            Some(frame(r#"{"ready":true,"active_revision":"bad"}"#)),
            Err(UNAVAILABLE),
        ),
        (
            hello.clone(),
            Some(frame(
                r#"{"ready":false,"ready":true,"active_revision":null}"#,
            )),
            Err(UNAVAILABLE),
        ),
        (hello, Some(live), Ok(revision)),
    ] {
        let server = listener.try_clone().unwrap();
        let worker = thread::spawn(move || {
            let (mut sock, _) = server.accept().unwrap();
            expect(&mut sock, json!({"versions":[1]}));
            sock.write_all(&negotiation).unwrap();
            if let Some(bytes) = response {
                expect(&mut sock, json!({"op":"health"}));
                for chunk in bytes.chunks(3) {
                    sock.write_all(chunk).unwrap();
                }
            }
        });
        assert_eq!(active_revision(), expected);
        worker.join().unwrap();
    }
    assert!(!root().join("log").exists());
    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        expect(&mut sock, json!({"versions":[1]}));
        sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut byte = [0];
        assert_eq!(sock.read(&mut byte).unwrap(), 0);
    });
    assert_eq!(active_revision(), Err(UNAVAILABLE));
    server.join().unwrap();
}

#[test]
fn station_recovery_reuses_one_durable_attempt_after_a_lost_reply() {
    use std::os::unix::net::UnixListener;
    controller();
    for name in [
        "etc/rpt-advanced-management",
        "var/lib/rpt-advanced",
        "run/rpt-advanced",
    ] {
        fs::create_dir_all(root().join(name)).unwrap();
    }
    for name in ["station-probe", "station-recovery"] {
        put(&format!("etc/rpt-advanced-management/{name}"), "");
    }
    let activation =
        UnixListener::bind(root().join("run/rpt-advanced/station-recovery.sock")).unwrap();
    let health = UnixListener::bind(root().join("run/rpt-advanced/station-probe.sock")).unwrap();
    let revision = identity(REV).unwrap();
    let boot = Uuid::new_v4();
    let etag = format!("\"{}\"", "d".repeat(64));
    let desired = json!({"revision":revision,"boot":boot,"etag":etag,"pending":true});
    let file = path(JOB_ROOT).join("station-recovery.json");
    let serve = |station: Value, replies: Vec<(&'static str, Value)>| {
        let listener = activation.try_clone().unwrap();
        let checkpoint = file.clone();
        thread::spawn(move || {
            for (op, result) in std::iter::once(("desired", station)).chain(replies) {
                let (mut socket, _) = listener.accept().unwrap();
                expect(&mut socket, json!({"versions":[1]}));
                socket.write_all(&frame(r#"{"version":1}"#)).unwrap();
                let mut message = json!({"op":op});
                if op != "desired" {
                    let saved = load(&checkpoint).unwrap();
                    message["request"] = saved["request"].clone();
                    message["boot"] = json!(boot);
                    if op == "apply" {
                        message["etag"] = json!(format!("\"{}\"", "d".repeat(64)));
                        message["revision"] = json!(revision);
                    }
                }
                expect(&mut socket, message);
                if !result.is_null() {
                    socket.write_all(&frame(&result.to_string())).unwrap();
                }
            }
        })
    };
    for (field, value, result) in [
        ("boot", json!(Uuid::nil()), Err(UNKNOWN)),
        ("revision", json!(Uuid::new_v4()), Err("revision_conflict")),
        ("etag", json!("not-quoted"), Err(UNKNOWN)),
        ("etag", json!("\"abc\""), Err(UNKNOWN)),
        (
            "etag",
            json!(format!("\"{}\"", "Z".repeat(64))),
            Err(UNKNOWN),
        ),
        ("pending", json!(false), Ok(())),
    ] {
        let mut station = desired.clone();
        station[field] = value;
        let handler = serve(station, vec![]);
        assert_eq!(recovery::activate(revision), result);
        handler.join().unwrap();
        assert!(!file.exists());
    }
    let handler = serve(
        desired.clone(),
        vec![
            ("apply", Value::Null),
            ("receipt", json!({"state":"submitted"})),
        ],
    );
    assert_eq!(start(revision), Err(UNKNOWN));
    handler.join().unwrap();
    let saved = load(&file).unwrap();
    assert_eq!(saved["etag"], etag);
    assert_eq!(saved["revision"], json!(revision));
    assert_eq!(saved["boot"], json!(boot));
    assert!(identity(saved["request"].as_str().unwrap()).is_ok());
    for (station_boot, tag, second) in [
        (Uuid::new_v4(), etag.clone(), "receipt"),
        (boot, etag.replace('d', "f"), "receipt"),
        (boot, etag.clone(), "apply"),
    ] {
        let mut current = desired.clone();
        current["boot"] = json!(station_boot);
        current["etag"] = json!(tag);
        let handler = serve(
            current,
            vec![
                ("receipt", json!({"error":"missing"})),
                (second, json!({"error":"busy"})),
            ],
        );
        assert_eq!(recovery::activate(revision), Err(UNKNOWN));
        handler.join().unwrap();
        assert_eq!(load(&file).unwrap(), saved);
    }
    for (reply, expected) in [
        (json!({"error":"conflict"}), Err(UNKNOWN)),
        (json!({"state":"indeterminate"}), Err(UNKNOWN)),
        (json!({"state":"rejected"}), Err("activation_failed")),
    ] {
        let handler = serve(desired.clone(), vec![("receipt", reply)]);
        assert_eq!(recovery::activate(revision), expected);
        handler.join().unwrap();
    }
    let handler = serve(desired, vec![("receipt", json!({"state":"completed"}))]);
    let witness = thread::spawn(move || {
        let (mut socket, _) = health.accept().unwrap();
        expect(&mut socket, json!({"versions":[1]}));
        socket.write_all(&frame(r#"{"version":1}"#)).unwrap();
        expect(&mut socket, json!({"op":"health"}));
        socket
            .write_all(&frame(
                &json!({"ready":true,"active_revision":revision}).to_string(),
            ))
            .unwrap();
    });
    assert_eq!(start(revision), Ok(NEW.to_string()));
    handler.join().unwrap();
    witness.join().unwrap();
    assert_eq!(load(&file).unwrap(), saved);
    assert!(!log().contains("rpt-advanced-cli"));
    fs::write(&file, b"{}").unwrap();
    assert_eq!(recovery::activate(revision), Err(UNKNOWN));
}

#[test]
fn recovery_requires_the_station_probe_before_dispatch() {
    controller();
    fs::create_dir_all(root().join("etc/rpt-advanced-management")).unwrap();
    put("etc/rpt-advanced-management/station-recovery", "");
    assert_eq!(start(Uuid::parse_str(REV).unwrap()), Err(UNAVAILABLE));
    assert!(!root().join("received").exists());
    assert!(!log().contains("rpt-advanced-cli"));
}

#[test]
fn restricted_health_and_restart_require_a_different_invocation() {
    controller();
    let request = Uuid::new_v4();
    let revision = Uuid::parse_str(REV).unwrap();
    assert_eq!(active_revision(), Ok(revision));
    let restart = "restart_controller";
    let result = execute(request, restart, None).unwrap();
    assert_eq!(result["active_revision"], REV);
    assert_eq!(reconcile(request).unwrap(), result);
    assert!(log().contains("restart rpt-advanced.service"));
    assert!(!log().contains("rpt-advanced.cli.client-cert"));
    assert_eq!(
        execute(Uuid::new_v4(), restart, None),
        Err("controller_unavailable")
    );
    for value in [
        r#"{"status":{"ready":false,"active_revision":null}}"#,
        r#"{"status":{"ready":true,"active_revision":"bogus"}}"#,
        "not json",
    ] {
        put("probe", value);
        assert!(active_revision().is_err());
    }
}

#[test]
fn restore_rechecks_the_desired_revision_and_applies_its_strong_validator_only() {
    controller();
    let revision = Uuid::parse_str(REV).unwrap();
    stop().unwrap();
    assert_eq!(start(revision).unwrap(), NEW);
    let received: Value =
        serde_json::from_slice(&fs::read(root().join("received")).unwrap()).unwrap();
    assert_eq!(received["configuration"]["desired_etag"], r#""etag""#);
    assert_eq!(
        received["configuration"]["action"]["action"],
        "apply_configuration"
    );
    put("desired", r#"{"desired_revision":"different"}"#);
    assert_eq!(start(revision), Err("revision_conflict"));
    put(
        "health",
        &json!({"status":{"desired_revision":REV,"historical_activation":"confirmed"}}).to_string(),
    );
    assert_eq!(start(revision).unwrap(), NEW);
    assert_eq!(log().matches(" operation submit ").count(), 1);
    ready(OLD);
    assert_eq!(start(revision), Err("activation_failed"));
}

#[test]
fn reboot_confirmation_survives_replacement_without_replaying_any_action() {
    controller();
    let request = Uuid::new_v4();
    put("proc/sys/kernel/random/boot_id", OLD);
    assert_eq!(execute(request, "reboot_host", None), Err("reboot_pending"));
    assert_eq!(reconcile(request), Err("reboot_pending"));
    // An accepted shutdown may be canceled later. Never wedge the global lease.
    let mut canceled = load(&journal()).unwrap();
    canceled["before"]["deadline"] = json!(0);
    save(&journal(), &canceled).unwrap();
    assert_eq!(reconcile(request), Err(UNKNOWN));
    put("proc/sys/kernel/random/boot_id", NEW);
    assert!(reconcile(request).is_ok());
    assert_eq!(log().matches(" reboot").count(), 1);
    assert_eq!(
        execute(request, "reboot_host", Some((ID, NEXT))),
        Err("invalid_action")
    );
    assert_eq!(execute(request, "unknown", None), Err("invalid_action"));
}

#[test]
fn stop_and_restart_require_observed_state_and_stable_invocation() {
    controller();
    put("invocation", "");
    let id = Uuid::new_v4();
    assert!(execute(id, "restart_controller", None).is_ok());
    program("systemctl", "echo active");
    assert_eq!(stop(), Err(UNAVAILABLE));
    program(
        "systemctl",
        "cat invocation; echo 808e4c9c781d46daba9b4162433a1bde >invocation",
    );
    assert_eq!(reconcile(id), Err(UNKNOWN));
    assert_eq!(start(Uuid::new_v4()), Err("revision_conflict"));
}

#[test]
fn no_boot_or_package_mutation_with_failed_or_ambiguous_checkpoint() {
    controller();
    let id = Uuid::new_v4();
    put("proc/sys/kernel/random/boot_id", OLD);
    fs::create_dir(journal()).unwrap();
    assert_eq!(execute(id, "reboot_host", None), Err("storage"));
    assert!(!root().join("log").exists());
    fs::remove_dir(journal()).unwrap();
    record(id, "unknown", json!(null)).unwrap();
    assert_eq!(reconcile(id), Err(UNKNOWN));
    packages();
    put("policy", "demo:amd64:\n  Candidate: 1.0\n");
    execute(id, ALL, None).unwrap();
    assert_eq!(reconcile(id), Err(UNKNOWN));
    assert_eq!(log().matches("apt-get ").count(), 2);
}

#[test]
fn package_metadata_cannot_be_inferred_after_tool_failure() {
    packages();
    program(
        "dpkg",
        r#"if test "$1" = --print-architecture; then echo amd64; else exit 2; fi"#,
    );
    assert_eq!(inventory(), Err("package_failure"));
    program("dpkg-query", "exit 1");
    assert_eq!(inventory(), Err("package_failure"));
}

#[test]
fn unavailable_controller_and_rejected_activation_cannot_complete_restore() {
    controller();
    let revision = Uuid::parse_str(REV).unwrap();
    program(
        "rpt-advanced-cli",
        r#"case " $* " in
    *" get /api/v1/health/ "*) cat health ;;
    *" get /api/v1/status/desired/ "*) cat desired; echo 'ETag: "etag"' >&2 ;;
    *) cat >/dev/null; exit 2 ;;
esac"#,
    );
    assert_eq!(start(revision), Err("activation_failed"));
    assert_eq!(log().matches(" operation submit ").count(), 1);
    program("rpt-advanced-cli", "exit 1");
    assert_eq!(start(revision), Err(UNAVAILABLE));
}

#[test]
fn unknown_reboot_dispatch_and_missing_prior_identity_are_not_confirmations() {
    let request = Uuid::new_v4();
    put("proc/sys/kernel/random/boot_id", OLD);
    program("systemctl", "exit 1");
    assert_eq!(execute(request, "reboot_host", None), Err(UNAVAILABLE));
    assert_eq!(reconcile(request), Err(UNKNOWN));
    put("proc/sys/kernel/random/boot_id", NEW);
    assert!(reconcile(request).is_ok());
    controller();
    save(
        &journal(),
        &json!({"request_id":request,"action":"restart_controller"}),
    )
    .unwrap();
    assert_eq!(reconcile(request), Err(UNKNOWN));
}

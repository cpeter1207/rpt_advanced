//! Local package inventory, fixed APT transactions and verified systemd actions.
//! Only the isolated job unit executes these actions. Its one in-flight checkpoint
//! is durable before dispatch and a replacement worker only observes the result.
use crate::{JOB_ROOT, Result, load, save};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(crate) mod clock;
pub(crate) mod network;
pub(crate) mod services;
pub(crate) use clock::{clock_status, configure_clock, validate_clock};
mod packages;
mod probe;
mod recovery;
pub use packages::{cached_inventory, inventory, validate};

#[cfg(test)]
pub(crate) mod tests;

const UNIT: &str = "rpt-advanced.service";
const UNAVAILABLE: &str = "controller_unavailable";
const UNKNOWN: &str = "indeterminate";
const PENDING: &str = "reboot_pending";

fn path(file: &str) -> PathBuf {
    #[cfg(test)]
    let root = tests::root();
    #[cfg(not(test))]
    let root = PathBuf::from("/");
    root.join(file.trim_start_matches('/'))
}

fn journal() -> PathBuf {
    path(JOB_ROOT).join("system-action.json")
}

/// No environment inherited from the REST process or caller. All tools and
/// service names are constants. Only validated package selectors enter argv.
fn command(tool: &str) -> Command {
    let mut cmd = Command::new(path("usr/bin").join(tool));
    #[cfg(test)]
    tests::interpret_fixture(&mut cmd);
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    cmd
}

/// Standard error may contain private source URLs, configured paths or
/// credential diagnostics. Never forward it to receipts or the journal.
fn checked(output: std::io::Result<Output>, error: &'static str) -> Result<Output> {
    output.ok().filter(|o| o.status.success()).ok_or(error)
}

fn control(args: &[&str]) -> Result<String> {
    let output = checked(command("systemctl").args(args).output(), UNAVAILABLE)?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn identity(input: &str) -> Result<Uuid> {
    Uuid::parse_str(input.trim())
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or(UNAVAILABLE)
}

/// Boot-relative time survives a worker restart and ignores wall clock steps.
fn uptime() -> i64 {
    rustix::time::clock_gettime(rustix::time::ClockId::Boottime).tv_sec
}

fn boot() -> Result<Uuid> {
    identity(
        &fs::read_to_string(path("proc/sys/kernel/random/boot_id"))
            .ok()
            .ok_or(UNAVAILABLE)?,
    )
}

/// A stopped station may legitimately have no invocation before restart.
fn invocation() -> Result<Option<Uuid>> {
    let id = control(&["show", "--property=InvocationID", "--value", UNIT])?;
    if id.is_empty() {
        return Ok(None);
    }
    identity(&id).map(Some)
}

/// Bound retries by elapsed time, including the cost of failed TLS requests.
fn during_start<T>(observe: &mut dyn FnMut() -> Result<T>) -> Result<T> {
    #[cfg(test)]
    const BUDGET: Duration = Duration::from_millis(100);
    #[cfg(not(test))]
    const BUDGET: Duration = Duration::from_secs(15);
    let deadline = Instant::now() + BUDGET;
    loop {
        let observed = observe();
        if observed.is_ok() || Instant::now() >= deadline {
            return observed;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// Reuse the installed bounded, loopback-only mTLS client. Explicit health
/// hrefs work with the probe's GET-only allowlist without root discovery.
fn controller(role: &str, args: &[&str], body: Option<Value>) -> Result<Output> {
    #[cfg(test)]
    let credentials = Some(tests::root());
    #[cfg(not(test))]
    let credentials = std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from);
    let root = credentials.ok_or("credentials_unavailable")?;
    let mut cmd = command("rpt-advanced-cli");
    cmd.args(["--url", "https://localhost:8443/api/v1/"]);
    for (option, name) in [
        ("--ca", "server-ca"),
        ("--cert", "client-cert"),
        ("--key", "client-key"),
    ] {
        cmd.arg(option)
            .arg(root.join(format!("rpt-advanced.{role}.{name}")));
    }
    cmd.args(args);
    let Some(data) = body else {
        return checked(cmd.output(), UNAVAILABLE);
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
        .ok_or(UNAVAILABLE)?;
    let sent = child
        .stdin
        .take()
        .expect("CLI pipe")
        .write_all(data.to_string().as_bytes());
    let output = child.wait_with_output();
    sent.ok().ok_or("activation_failed")?;
    checked(output, "activation_failed")
}

fn read(role: &str, href: &str) -> Result<(Value, String)> {
    let response = controller(role, &["get", href], None)?;
    let body = serde_json::from_slice(&response.stdout)
        .ok()
        .ok_or(UNAVAILABLE)?;
    Ok((body, String::from_utf8_lossy(&response.stderr).into_owned()))
}

fn health(role: &str) -> Result<Value> {
    let (body, _) = read(role, "/api/v1/health/")?;
    Ok(body["status"].clone())
}

fn station_probe() -> Result<bool> {
    path("etc/rpt-advanced-management/station-probe")
        .try_exists()
        .map_err(|_| UNAVAILABLE)
}

/// Return a live revision only when the restricted controller probe is ready.
pub fn active_revision() -> Result<Uuid> {
    if station_probe()? {
        return probe::observe().map_err(|_| UNAVAILABLE);
    }
    let state = health("probe")?;
    if state["ready"] != true {
        return Err(UNAVAILABLE);
    }
    identity(state["active_revision"].as_str().ok_or(UNAVAILABLE)?)
}

fn running(before: Option<Uuid>) -> Result<Value> {
    let id = invocation()?.ok_or(UNAVAILABLE)?;
    let revision = active_revision()?;
    if Some(id) == before || invocation()? != Some(id) {
        return Err(UNAVAILABLE);
    }
    Ok(json!({"invocation_id":id.simple().to_string(),"active_revision":revision}))
}

/// An intentional systemd stop must finish before offline lease acquisition.
pub fn stop() -> Result<()> {
    control(&["stop", UNIT])?;
    if control(&["show", "--property=ActiveState", "--value", UNIT])? != "inactive" {
        return Err(UNAVAILABLE);
    }
    Ok(())
}

/// Resume ordinary startup without authorizing a pending configuration.
pub(crate) fn resume() -> Result<()> {
    control(&["start", UNIT]).map(drop)
}

/// Activate with the operator credential on an HTTPS-managed image.
fn activate_https(revision: Uuid) -> Result<()> {
    let status = during_start(&mut || health("cli"))?;
    if status["desired_revision"] != json!(revision) {
        return Err("revision_conflict");
    }
    if status["historical_activation"] == "pending" {
        let (desired, headers) = read("cli", "/api/v1/status/desired/")?;
        if desired["desired_revision"] != json!(revision) {
            return Err("revision_conflict");
        }
        let tag = headers
            .lines()
            .find_map(|line| line.strip_prefix("ETag: "))
            .ok_or(UNAVAILABLE)?;
        let body = json!({"configuration":{"submitted":true,"action":{"action":"apply_configuration"},"desired_etag":tag}});
        controller("cli", &["operation", "submit", "-"], Some(body))?;
    }
    Ok(())
}

/// Admit only the restored revision and confirm it under a stable invocation.
pub fn start(revision: Uuid) -> Result<String> {
    resume()?;
    if path("etc/rpt-advanced-management/station-recovery")
        .try_exists()
        .map_err(|_| UNAVAILABLE)?
    {
        if !station_probe()? {
            return Err(UNAVAILABLE);
        }
        recovery::activate(revision)?;
    } else {
        activate_https(revision)?;
    }
    let live = during_start(&mut || running(None))?;
    if live["active_revision"] != json!(revision) {
        return Err("activation_failed");
    }
    live["invocation_id"]
        .as_str()
        .map(str::to_owned)
        .ok_or(UNAVAILABLE)
}

fn record(id: Uuid, action: &str, before: Value) -> Result<()> {
    save(
        &journal(),
        &json!({"request_id":id,"action":action,"before":before}),
    )
}

/// Execute a typed job while the appliance-operation lease is held.
pub fn execute(request_id: Uuid, action: &str, package: Option<(&str, &str)>) -> Result<Value> {
    match (action, package) {
        ("refresh_packages", None) => packages::refresh(),
        ("upgrade_package" | "rollback_package", Some((id, version))) => {
            validate(id, version)?;
            packages::upgrade(request_id, action, package)
        }
        ("upgrade_all_packages", None) => packages::upgrade(request_id, action, None),
        ("restart_controller", None) => {
            let previous = invocation()?;
            record(request_id, action, json!(previous))?;
            control(&["restart", UNIT])?;
            during_start(&mut || running(previous))
        }
        ("reboot_host", None) => {
            let previous = boot()?;
            let checkpoint = |deadline: i64| {
                record(
                    request_id,
                    action,
                    json!({"boot_id":previous,"deadline":deadline}),
                )
            };
            checkpoint(0)?;
            control(&["--no-block", "reboot"])?;
            // Allow shutdown five minutes on this boot. Only a new boot
            // confirms success, even if systemd accepted the request.
            checkpoint(uptime() + 300).ok().ok_or(UNKNOWN)?;
            Err(PENDING)
        }
        _ => Err("invalid_action"),
    }
}

/// Resolve a lost result without ever replaying an APT or systemd mutation.
pub fn reconcile(request_id: Uuid) -> Result<Value> {
    let saved = load(&journal()).ok().ok_or(UNKNOWN)?;
    if saved["request_id"] != json!(request_id) {
        return Err(UNKNOWN);
    }
    let before = saved.get("before").ok_or(UNKNOWN)?;
    match saved["action"].as_str() {
        Some("reboot_host") => {
            let prior: Uuid = serde_json::from_value(before["boot_id"].clone())
                .ok()
                .ok_or(UNKNOWN)?;
            let current = boot().ok().ok_or(UNKNOWN)?;
            if current == prior {
                let deadline = before["deadline"].as_i64().unwrap_or_default();
                return Err(if deadline > uptime() {
                    PENDING
                } else {
                    UNKNOWN
                });
            }
            Ok(json!({"boot_id":current}))
        }
        Some("restart_controller") => {
            let previous = serde_json::from_value(before.clone()).ok().ok_or(UNKNOWN)?;
            running(previous).ok().ok_or(UNKNOWN)
        }
        Some("upgrade_package" | "upgrade_all_packages" | "rollback_package") => {
            packages::outcome(before, true)
        }
        _ => Err(UNKNOWN),
    }
}

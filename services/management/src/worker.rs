//! One accepted systemd connection per job. The HTTPS service does not
//! inherit any package, store, probe or system-control credentials.
use crate::{
    JOB_ROOT, Result,
    api::{Action, Call, Task},
    archive, destination, load, save, system,
};
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::{fd::AsFd, unix::fs::MetadataExt},
    path::Path,
};
use uuid::Uuid;
mod inventory;
#[cfg(test)]
mod tests;

pub const SOCKET: &str = "/run/rpt-advanced-management-job.sock";

/// Verify the kernel-reported UID for this connection before exchanging requests.
pub(crate) fn peer(stream: impl AsFd, uid: u32) -> Result<()> {
    rustix::net::sockopt::socket_peercred(stream)
        .ok()
        .filter(|p| p.uid.as_raw() == uid)
        .map(drop)
        .ok_or("forbidden")
}

fn receive(input: impl Read) -> Result<Call> {
    let mut body = Vec::new();
    input
        .take(131073)
        .read_to_end(&mut body)
        .map_err(|_| "unavailable")?;
    if body.len() > 131072 {
        return Err("too_large");
    }
    serde_json::from_slice(&body).map_err(|_| "invalid")
}

/// Reply before beginning work. A closed connection never cancels a committed action.
pub fn serve() -> Result<()> {
    service(
        Path::new(JOB_ROOT),
        Path::new(SOCKET),
        std::io::stdin().lock(),
        std::io::stdout().lock(),
    )
}

fn service(
    root: &Path,
    socket: &Path,
    input: impl AsFd + Read,
    out: impl Write + AsFd,
) -> Result<()> {
    let owner = std::fs::metadata(socket).map_err(|_| "unavailable")?.uid();
    peer(&input, owner)?;
    let request = receive(input)?;
    let mut output = Some(out);
    let result = handle(
        root,
        request,
        |reply| {
            let mut out = output.take().expect("one response per call");
            let _ = serde_json::to_writer(&mut out, &json!({"result":reply}));
            let _ = out.flush();
            // Publish EOF even while the fixed-purpose job keeps its own process.
            let _ = rustix::net::shutdown(&out, rustix::net::Shutdown::Write);
        },
        execute,
    );
    if let (Err(error), Some(out)) = (result, output) {
        let _ = serde_json::to_writer(out, &json!({"error":error}));
    }
    result
}

/// Offline recovery and user jobs must never own the station simultaneously.
pub struct Lease(File);
impl Drop for Lease {
    fn drop(&mut self) {
        // A concurrent fork can hold an extra descriptor until exec.
        let _ = flock(&self.0, FlockOperation::Unlock);
    }
}
/// Acquire the process-independent transaction lock without waiting on a job.
pub fn lock(root: &Path) -> Result<Lease> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("worker.lock"))
        .map_err(|_| "storage")?;
    flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|_| "busy")?;
    Ok(Lease(file))
}

#[derive(Serialize, Deserialize)]
struct Job {
    id: Uuid,
    task: Task,
    receipt: Value,
}
impl Job {
    fn finish(&mut self, result: Result<Value>) {
        self.receipt = match result {
            Ok(detail) if detail["error"] == "store_changed" => {
                json!({"state":"failed","error":"store_changed","result":detail})
            }
            Ok(detail) if detail["rolled_back"] == true => {
                json!({"state":"failed","error":"activation_failed","result":detail})
            }
            Ok(detail) => json!({"state":"succeeded","result":detail}),
            Err("reboot_pending") => json!({"state":"running","detail":"reboot_pending"}),
            Err("indeterminate") => json!({"state":"indeterminate"}),
            Err(code) => json!({"state":"failed","error":code}),
        };
    }
    fn recover(&self, root: &Path, inventory: impl FnOnce() -> Result<Value>) -> Result<Value> {
        match &self.task {
            Task::Manual(Action::RestoreBackup { .. }) => {
                let data =
                    load(&root.join("restore-result.json")).map_err(|_| "recovery_required")?;
                if data["request_id"] == json!(self.id) {
                    Ok(data)
                } else {
                    Err("recovery_required")
                }
            }
            Task::Manual(Action::CreateBackup {}) | Task::Scheduled => inventory()?
                .as_array()
                .and_then(|a| a.iter().find(|v| v["request_id"] == json!(self.id)))
                .cloned()
                .ok_or("indeterminate"),
            Task::Switch(target) => {
                let status = destination::recover()?;
                if status["configuration"] == *target {
                    Ok(status)
                } else {
                    Err("indeterminate")
                }
            }
            Task::Manual(_) => system::reconcile(self.id),
        }
    }
}

fn handle(
    root: &Path,
    call: Call,
    mut reply: impl FnMut(&Value),
    run: impl FnOnce(Uuid, &Task) -> Result<Value>,
) -> Result<()> {
    let (id, task) = match call {
        Call::Run { id, task } => (id, Some(task)),
        Call::Receipt { id } => (id, None),
        Call::Destination => {
            reply(&destination::status()?);
            return Ok(());
        }
        Call::Packages => {
            reply(&system::cached_inventory()?);
            return Ok(());
        }
        Call::Clock => {
            reply(&system::clock_status()?);
            return Ok(());
        }
        Call::Services => {
            reply(&system::services::list()?);
            return Ok(());
        }
        Call::Network { request } => {
            reply(&system::network::handle(request)?);
            return Ok(());
        }
        Call::Logs { path } => {
            reply(&crate::api::logs::read(Path::new("/var/log"), &path)?);
            return Ok(());
        }
        Call::Backups => return inventory::read(root, reply),
    };
    let path = root.join("job.json");
    let lease = lock(root);
    let restoring = || {
        root.join("restore.json")
            .try_exists()
            .map_err(|_| "storage")
    };
    let pending = restoring()?;
    if path.try_exists().map_err(|_| "storage")? {
        let mut job: Job = serde_json::from_value(load(&path)?).map_err(|_| "storage")?;
        if job.receipt["state"] == "running" && lease.is_ok() && !pending {
            job.finish(job.recover(root, archive::inventory));
            save(&path, &json!(job))?;
        }
        if job.id == id {
            if task.as_ref().is_some_and(|t| *t != job.task) {
                return Err("frozen");
            }
            reply(&job.receipt);
            return Ok(());
        }
        if job.receipt["state"] == "running" {
            return Err("busy");
        }
    }
    if pending {
        return Err("busy");
    }
    let task = task.ok_or("unknown_receipt")?;
    let _lease = lease?;
    let mut job = Job {
        id,
        task,
        receipt: json!({"state":"running"}),
    };
    save(&path, &json!(job))?;
    reply(&job.receipt);
    let result = run(id, &job.task);
    // Only the lease holder can create a restore intent. Even a stop or
    // storage error can leave it live for offline recovery on the next boot.
    if restoring()? {
        job.receipt = json!({"state":"running","detail":"recovery_pending"});
    } else {
        job.finish(result);
    }
    save(&path, &json!(job))
}

fn execute(id: Uuid, task: &Task) -> Result<Value> {
    match task {
        Task::Switch(target) => destination::switch(target),
        Task::Scheduled => archive::backup(id, "scheduled"),
        Task::Manual(action) => match action {
            Action::CreateBackup {} => archive::backup(id, "manual"),
            Action::RestoreBackup {
                backup_id,
                destination_id,
            } => archive::restore(id, *backup_id, *destination_id),
            Action::UpgradePackage {
                package_id,
                candidate_version,
            } => system::execute(id, "upgrade_package", Some((package_id, candidate_version))),
            Action::RefreshPackages {} => system::execute(id, "refresh_packages", None),
            Action::RollbackPackage {
                package_id,
                candidate_version,
            } => system::execute(
                id,
                "rollback_package",
                Some((package_id, candidate_version)),
            ),
            Action::UpgradeAllPackages {} => system::execute(id, "upgrade_all_packages", None),
            Action::ConfigureClock {
                timezone,
                pool,
                ntp,
                local_time,
            } => system::configure_clock(timezone, pool, *ntp, local_time.as_deref()),
            Action::Service { unit, operation } => system::services::apply(unit, operation),
            Action::RestartController {} => system::execute(id, "restart_controller", None),
            Action::RebootHost {} => system::execute(id, "reboot_host", None),
        },
    }
}

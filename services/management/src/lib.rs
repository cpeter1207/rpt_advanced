//! Appliance management and fixed-purpose local jobs.
#![deny(warnings)]

use serde_json::Value;
use std::path::Path;

pub mod archive;
pub mod destination;
pub mod system;

/// Public errors contain only stable codes, never inputs or OS messages.
pub type Result<T> = std::result::Result<T, &'static str>;
/// Protected worker state, separate from unprivileged API storage.
pub const JOB_ROOT: &str = "/var/lib/rpt-advanced-management-jobs";

/// Replace local JSON state only after flushing the private staging file.
pub fn save(path: &Path, value: &Value) -> Result<()> {
    use std::{fs, io::Write, os::unix::fs::OpenOptionsExt};
    let parent = path.parent().ok_or("storage")?;
    let tmp = parent.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let install = || -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(value.to_string().as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        fs::File::open(parent)?.sync_all()
    };
    install().map_err(|_| {
        let _ = fs::remove_file(tmp);
        "storage"
    })
}

/// Read a previously committed local document.
pub fn load(path: &Path) -> Result<Value> {
    serde_json::from_reader(std::fs::File::open(path).map_err(|_| "storage")?)
        .map_err(|_| "storage")
}
pub mod api;
pub mod listener;
pub mod schedule;
pub mod worker;

/// Separate systemd identities and filesystem permissions constrain the roles.
pub fn entry(args: &[String], state: &Path, jobs: &Path, credentials: &Path) -> Result<()> {
    let words = args.iter().map(String::as_str).collect::<Vec<_>>();
    match words.as_slice() {
        ["serve"] => listener::serve(state, credentials, 8445),
        ["tick"] => listener::timer(state),
        ["job"] => worker::serve(),
        ["destination"] => destination::recover().map(drop),
        ["offline"] | ["finish"] => {
            let _lease = worker::lock(jobs)?;
            if args[0] == "offline" {
                archive::recover().map(drop)
            } else {
                archive::finish_recovery().map(drop)
            }
        }
        ["export" | "import", _] => archive::recovery_cli(args),
        _ => Err("usage"),
    }
}
#[cfg(test)]
mod tests;

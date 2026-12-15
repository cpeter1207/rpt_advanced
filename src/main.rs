//! systemd invokes a fixed role. Only offline recovery accepts a file name.
#![deny(warnings)]
use rpt_advanced_management::{JOB_ROOT, entry};
use std::{path::Path, process::ExitCode};

fn main() -> ExitCode {
    let credentials = std::env::var_os("CREDENTIALS_DIRECTORY").unwrap_or_default();
    let args: Vec<_> = std::env::args().skip(1).collect();
    entry(
        &args,
        Path::new("/var/lib/rpt-advanced-management"),
        Path::new(JOB_ROOT),
        Path::new(&credentials),
    )
    .map_or_else(
        |code| {
            eprintln!("management: {code}");
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}

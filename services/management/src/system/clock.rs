//! Host-local wall clock, zoneinfo and systemd-timesyncd settings.
use super::{Result, Value, checked, command, fs, json, path};
use std::{io::Write, net::IpAddr, os::unix::fs::PermissionsExt, path::PathBuf};

const INVALID: &str = "invalid_clock";
const UNAVAILABLE: &str = "clock_unavailable";

fn timesync() -> PathBuf {
    path("etc/systemd/timesyncd.conf.d/90-rpt-advanced.conf")
}

fn output(tool: &str, args: &[&str]) -> Result<String> {
    let result = checked(command(tool).args(args).output(), UNAVAILABLE)?;
    Ok(String::from_utf8_lossy(&result.stdout).trim().to_owned())
}

fn timedate(args: &[&str]) -> Result<String> {
    output("timedatectl", args)
}

fn zones() -> Result<String> {
    timedate(&["list-timezones"])
}

pub(crate) fn clock_status() -> Result<Value> {
    let timezone = timedate(&["show", "-p", "Timezone", "--value"])?;
    let ntp = timedate(&["show", "-p", "NTP", "--value"])? == "yes";
    let pool = match fs::read_to_string(timesync()) {
        Ok(data) => data
            .lines()
            .filter_map(|l| l.strip_prefix("NTP="))
            .next_back()
            .unwrap_or_default()
            .to_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return Err(UNAVAILABLE),
    };
    Ok(json!({
        "now":output("date",&["+%FT%T"])?,
        "timezone":timezone,
        "zones":zones()?.lines().collect::<Vec<_>>(),
        "ntp":ntp,
        "pool":pool,
    }))
}

fn server(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
        || host
            .strip_suffix('.')
            .unwrap_or(host)
            .split('.')
            .all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
            })
}

pub(crate) fn validate_clock(
    timezone: &str,
    pool: &str,
    ntp: bool,
    local_time: Option<&str>,
) -> Result<()> {
    if timezone.is_empty()
        || timezone.len() > 128
        || timezone.starts_with('-')
        || !timezone
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"_+-/".contains(&v))
        || pool.len() > 1024
        || !pool.split_ascii_whitespace().all(server)
    {
        return Err(INVALID);
    }
    if let Some(local) = local_time {
        let pattern = b"0000-00-00T00:00:00";
        if ntp
            || !matches!(local.len(), 16 | 19)
            || !local.bytes().zip(pattern).all(|(v, &format)| {
                if format == b'0' {
                    v.is_ascii_digit()
                } else {
                    v == format
                }
            })
        {
            return Err(INVALID);
        }
    }
    Ok(())
}

/// The worker serializes changes. A non-.conf temporary file cannot be picked
/// up mid-write, even if timesyncd restarts independently.
fn write_pool(pool: &str) -> Result<()> {
    let destination = timesync();
    let directory = destination.parent().unwrap();
    let stage = destination.with_extension("tmp");
    let install = || -> std::io::Result<()> {
        if !directory.exists() {
            fs::create_dir_all(directory)?;
            fs::set_permissions(directory, fs::Permissions::from_mode(0o755))?;
        }
        let mut file = fs::File::create_new(&stage)?;
        writeln!(file, "[Time]\nNTP=\nNTP={pool}")?;
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        file.sync_all()?;
        fs::rename(&stage, &destination)
    };
    install().map_err(|_| {
        let _ = fs::remove_file(stage);
        UNAVAILABLE
    })
}

pub(crate) fn configure_clock(
    timezone: &str,
    pool: &str,
    ntp: bool,
    local_time: Option<&str>,
) -> Result<Value> {
    validate_clock(timezone, pool, ntp, local_time)?;
    if !zones()?.lines().any(|zone| zone == timezone) {
        return Err(INVALID);
    }
    let pool = pool.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
    timedate(&["set-timezone", timezone])?;
    write_pool(&pool)?;
    if ntp {
        timedate(&["set-ntp", "true"])?;
        output("systemctl", &["restart", "systemd-timesyncd.service"])?;
    } else {
        timedate(&["set-ntp", "false"])?;
        if let Some(local) = local_time {
            timedate(&["set-time", &local.replace('T', " ")])?;
        }
    }
    Ok(json!({}))
}

#[cfg(test)]
pub(crate) mod tests;

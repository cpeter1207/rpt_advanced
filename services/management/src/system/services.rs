//! Service inventory and single-unit actions for the privileged job worker.
use super::{Result, Value, checked, command, json};
use std::collections::BTreeMap;

const FAILURE: &str = "service_failure";

// systemctl accepts globs, paths and flags. Permit only one literal service name
// and verify it against systemd's inventory again at execution time.
fn service_name(name: &str) -> bool {
    name.len() <= 255
        && !name.starts_with('-')
        && name != ".service"
        && name.ends_with(".service")
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.@:-\\".contains(&c))
}

pub fn validate(unit: &str, operation: &str) -> Result<()> {
    if service_name(unit)
        && matches!(
            operation,
            "start" | "stop" | "restart" | "enable" | "disable"
        )
    {
        return Ok(());
    }
    Err("invalid")
}

fn rows(list: &str) -> Result<String> {
    let result = checked(
        command("systemctl")
            .args([
                list,
                "--all",
                "--type=service",
                "--plain",
                "--full",
                "--no-pager",
                "--no-legend",
            ])
            .output(),
        FAILURE,
    )?;
    String::from_utf8(result.stdout).map_err(|_| FAILURE)
}

struct Service {
    description: String,
    state: String,
    enabled: String,
}

fn inventory() -> Result<BTreeMap<String, Service>> {
    let mut units = BTreeMap::new();
    // Include installed, unloaded services so a stopped unit can be started.
    for line in rows("list-unit-files")?.lines() {
        let mut fields = line.split_whitespace();
        let unit = fields.next().ok_or(FAILURE)?;
        let enabled = fields.next().ok_or(FAILURE)?;
        if service_name(unit) && !unit.ends_with("@.service") && enabled != "alias" {
            units.insert(
                unit.to_owned(),
                Service {
                    description: String::new(),
                    state: "inactive".into(),
                    enabled: enabled.into(),
                },
            );
        }
    }
    // A running transient unit or template instance may have no file of its own.
    for line in rows("list-units")?.lines() {
        let mut fields = line.split_whitespace();
        let unit = fields.next().ok_or(FAILURE)?;
        let load = fields.next().ok_or(FAILURE)?;
        let active = fields.next().ok_or(FAILURE)?;
        let sub = fields.next().ok_or(FAILURE)?;
        if load == "not-found" || !service_name(unit) {
            continue;
        }
        let entry = units.entry(unit.to_owned()).or_insert_with(|| Service {
            description: String::new(),
            state: String::new(),
            enabled: "transient".into(),
        });
        entry.state = if active == "active" { sub } else { active }.into();
        entry.description = fields.collect::<Vec<_>>().join(" ");
    }
    Ok(units)
}

pub fn list() -> Result<Value> {
    let items: Vec<_> = inventory()?.into_iter().map(|(unit, service)| {
        json!({"unit":unit, "description":service.description, "state":service.state, "enabled":service.enabled})
    }).collect();
    Ok(json!({"items":items}))
}

pub fn apply(unit: &str, operation: &str) -> Result<Value> {
    validate(unit, operation)?;
    let units = inventory()?;
    let service = units.get(unit).ok_or("missing")?;
    // Changing the boot policy must never implicitly change the running state.
    if matches!(operation, "enable" | "disable")
        && !matches!(
            service.enabled.as_str(),
            "enabled" | "enabled-runtime" | "disabled"
        )
    {
        return Err("invalid");
    }
    checked(
        command("systemctl")
            .args(["--no-pager", "--no-ask-password", operation, "--", unit])
            .output(),
        FAILURE,
    )?;
    Ok(json!({"unit":unit,"operation":operation}))
}

#[cfg(test)]
pub(crate) mod tests;

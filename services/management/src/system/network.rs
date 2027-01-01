//! NetworkManager owns connection persistence, authentication and link selection.
//! Never include secret settings, command output or helper diagnostics in errors.
use super::{Result, command};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Write;
use std::net::Ipv4Addr;
use std::process::Stdio;
use uuid::Uuid;
use zeroize::Zeroizing;

const BAD: &str = "invalid";
const DOWN: &str = "unavailable";

fn nm(args: &[&str], input: &str) -> Result<String> {
    let mut child = command("nmcli")
        .args(["--wait", "16", "--terse"])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| DOWN)?;
    let written = child.stdin.take().unwrap().write_all(input.as_bytes());
    let output = child.wait_with_output().map_err(|_| DOWN)?;
    written.map_err(|_| DOWN)?;
    if !output.status.success() {
        return Err(DOWN);
    }
    String::from_utf8(output.stdout).map_err(|_| DOWN)
}

fn run(args: &[&str]) -> Result<String> {
    nm(args, "")
}

// In terse mode NetworkManager escapes both literal colons and backslashes.
fn rows(raw: &str) -> impl Iterator<Item = Vec<String>> + '_ {
    raw.lines().map(|line| {
        let mut fields = vec![String::new()];
        let mut chars = line.chars();
        while let Some(ch) = chars.next() {
            if ch == ':' {
                fields.push(String::new());
            } else {
                fields.last_mut().unwrap().push(if ch == '\\' {
                    chars.next().unwrap_or(ch)
                } else {
                    ch
                });
            }
        }
        fields
    })
}

fn devices() -> Result<Vec<Value>> {
    let mut devices = Vec::new();
    for row in rows(&run(&[
        "-f",
        "DEVICE,TYPE,STATE,CONNECTION",
        "device",
        "status",
    ])?) {
        if let [name, kind, state, connection] = row.as_slice()
            && matches!(kind.as_str(), "wifi" | "ethernet")
        {
            devices.push(json!({"name":name,"type":kind,"state":state,"connection":connection}));
        }
    }
    Ok(devices)
}

fn profiles() -> Result<Vec<Value>> {
    let mut profiles = Vec::new();
    for row in rows(&run(&[
        "-f",
        "UUID,TYPE,DEVICE,AUTOCONNECT,AUTOCONNECT-PRIORITY,NAME",
        "connection",
        "show",
    ])?) {
        let [id, kind, device, autojoin, priority, label] = row.as_slice() else {
            continue;
        };
        let kind = match kind.as_str() {
            "wifi" | "802-11-wireless" => "wifi",
            "ethernet" | "802-3-ethernet" => "ethernet",
            _ => continue,
        };
        let fields = run(&[
            "-e",
            "no",
            "-g",
            "connection.interface-name,ipv4.method,ipv4.addresses,ipv4.gateway,ipv4.dns",
            "connection",
            "show",
            "uuid",
            id,
        ])?;
        let mut values = fields.lines().chain(std::iter::repeat(""));
        profiles.push(json!({"id":id,"label":label,"type":kind,"device":device,
            "autojoin":autojoin=="yes","priority":priority.parse::<i32>().map_err(|_| DOWN)?,
            "interface":values.next(),"method":values.next(),"address":values.next(),
            "gateway":values.next(),"dns":values.next()}));
    }
    Ok(profiles)
}

fn scan() -> Result<Vec<Value>> {
    let mut networks = Vec::new();
    for row in rows(&run(&[
        "-f",
        "DEVICE,SSID,SECURITY,SIGNAL",
        "device",
        "wifi",
        "list",
        "--rescan",
        "yes",
    ])?) {
        if let [device, ssid, security, signal] = row.as_slice()
            && !ssid.is_empty()
            && !networks.iter().any(|n: &Value| {
                n["device"] == *device && n["ssid"] == *ssid && n["security"] == *security
            })
        {
            networks.push(json!({"device":device,"ssid":ssid,"security":security,"signal":signal}));
        }
    }
    Ok(networks)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Configure {
        id: Uuid,
        method: String,
        address: String,
        gateway: String,
        dns: String,
        autojoin: bool,
        priority: i16,
    },
    Connect {
        id: Uuid,
        device: String,
    },
    Forget {
        id: Uuid,
    },
    Join {
        device: String,
        ssid: String,
        security: String,
        password: String,
        priority: i16,
    },
}

fn address_list(input: &str) -> Result<String> {
    input
        .split(',')
        .map(|value| {
            let (address, prefix) = value.trim().split_once('/').ok_or(BAD)?;
            let address = address.parse::<Ipv4Addr>().map_err(|_| BAD)?;
            let prefix = prefix.parse::<u8>().ok().filter(|n| *n <= 32).ok_or(BAD)?;
            Ok(format!("{address}/{prefix}"))
        })
        .collect::<Result<Vec<_>>>()
        .map(|list| list.join(","))
}

/// Never change VPN, bridge, loopback or other service-owned profiles.
fn profile(id: Uuid) -> Result<Value> {
    profiles()?
        .into_iter()
        .find(|row| row["id"] == id.to_string())
        .ok_or(BAD)
}

fn check_device(device: &str, kind: &str) -> Result<()> {
    devices()?
        .iter()
        .any(|row| row["name"] == device && row["type"] == kind)
        .then_some(())
        .ok_or(BAD)
}

fn apply(request: Change) -> Result<()> {
    match request {
        Change::Configure {
            id,
            method,
            address,
            gateway,
            dns,
            autojoin,
            priority,
        } => {
            let row = profile(id)?;
            let id = id.to_string();
            let (address, gateway) = match method.as_str() {
                "manual" => (
                    address_list(&address)?,
                    gateway.parse::<Ipv4Addr>().map_err(|_| BAD)?.to_string(),
                ),
                "auto" => (String::new(), String::new()),
                _ => return Err(BAD),
            };
            let dns = dns
                .split_whitespace()
                .map(|v| {
                    v.parse::<Ipv4Addr>()
                        .map(|ip| ip.to_string())
                        .map_err(|_| BAD)
                })
                .collect::<Result<Vec<_>>>()?
                .join(",");
            let priority = priority.to_string();
            let auto = if autojoin { "yes" } else { "no" };
            let changes = [
                "ipv4.method",
                &method,
                "ipv4.addresses",
                &address,
                "ipv4.gateway",
                &gateway,
                "ipv4.dns",
                &dns,
                "ipv4.ignore-auto-dns",
                if dns.is_empty() { "no" } else { "yes" },
                "connection.autoconnect",
                auto,
                "connection.autoconnect-priority",
                &priority,
            ];
            // Stage changes in memory. Only save them to disk after the live
            // interface accepted the change. Keep the original profile on failure.
            if row["device"] != "" {
                let mut trial = vec!["connection", "modify", "--temporary", "uuid", &id];
                trial.extend(changes);
                run(&trial)?;
                if run(&["connection", "up", "uuid", &id]).is_err() {
                    run(&["connection", "reload"])?;
                    let _ = run(&["connection", "up", "uuid", &id]);
                    return Err(DOWN);
                }
            }
            let mut args = vec!["connection", "modify", "uuid", &id];
            args.extend(changes);
            run(&args)?;
        }
        Change::Connect { id, device } => {
            let row = profile(id)?;
            check_device(&device, row["type"].as_str().unwrap())?;
            run(&[
                "connection",
                "up",
                "uuid",
                &id.to_string(),
                "ifname",
                &device,
            ])?;
        }
        Change::Forget { id } => {
            let row = profile(id)?;
            if row["type"] != "wifi" || row["device"] != "" {
                return Err(BAD);
            }
            run(&["connection", "delete", "uuid", &id.to_string()])?;
        }
        Change::Join {
            device,
            ssid,
            security,
            password,
            priority,
        } => {
            let password = Zeroizing::new(password);
            check_device(&device, "wifi")?;
            if ssid.is_empty()
                || ssid.len() > 32
                || ssid.contains(char::is_control)
                || password.contains(char::is_control)
            {
                return Err(BAD);
            }
            let id = Uuid::new_v4().to_string();
            let priority = priority.to_string();
            let mut args = vec![
                "connection",
                "add",
                "type",
                "wifi",
                "ifname",
                &device,
                "con-name",
                &ssid,
                "ssid",
                &ssid,
                "connection.uuid",
                &id,
                "connection.autoconnect",
                "no",
                "connection.autoconnect-priority",
                &priority,
            ];
            let mut activate = vec!["connection", "up", "uuid", &id, "ifname", &device];
            let mut input = Zeroizing::new(String::new());
            if security != "open" {
                if !matches!(security.as_str(), "wpa-psk" | "sae") || password.is_empty() {
                    return Err(BAD);
                }
                args.extend(["wifi-sec.key-mgmt", &security]);
                // Never pass a Wi-Fi passphrase through an argument, a disk file
                // or a job receipt. NetworkManager's own saved profile owns it.
                activate.extend(["passwd-file", "/dev/stdin"]);
                input.push_str("802-11-wireless-security.psk:");
                input.push_str(&password);
                input.push('\n');
            }
            run(&args)?;
            if nm(&activate, &input).is_err() {
                run(&["connection", "delete", "uuid", &id])?;
                return Err(DOWN);
            }
            run(&[
                "connection",
                "modify",
                "uuid",
                &id,
                "connection.autoconnect",
                "yes",
            ])?;
        }
    }
    Ok(())
}

/// Read NetworkManager state, scan on explicit request, or apply an authorized edit.
pub fn handle(request: Value) -> Result<Value> {
    let networks = if request.is_null() {
        vec![]
    } else if request == json!({"action":"scan"}) {
        scan()?
    } else {
        apply(serde_json::from_value(request).map_err(|_| BAD)?)?;
        vec![]
    };
    Ok(json!({"devices":devices()?,"profiles":profiles()?,"networks":networks}))
}

#[cfg(test)]
pub(crate) mod tests;

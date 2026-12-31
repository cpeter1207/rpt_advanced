//! Signed APT reads and upgrades. Let dpkg decide Debian version ordering.
use super::{Result, UNKNOWN, Uuid, Value, checked, command, fs, json, path, record};
use serde::Serialize;
use std::{collections::BTreeMap, process::Stdio, time::UNIX_EPOCH};

const FAILURE: &str = "package_failure";
const INVALID: &str = "invalid_package";

/// Require plain package, architecture and version fields. APT patterns,
/// command options, release selectors and alternate files are not operands.
pub fn validate(package_id: &str, candidate_version: &str) -> Result<()> {
    let (name, arch) = package_id.split_once(':').ok_or(INVALID)?;
    let component = |part: &str, extra: &[u8]| {
        part.starts_with(|c: char| c.is_ascii_alphanumeric())
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || extra.contains(&b))
    };
    if name.len() < 2
        || !component(name, b".+-")
        || !component(arch, b"-")
        || !candidate_version.starts_with(|c: char| c.is_ascii_digit())
        || !candidate_version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+~:-".contains(&b))
    {
        return Err(INVALID);
    }
    Ok(())
}

#[derive(Serialize)]
struct Package {
    package_id: String,
    name: String,
    architecture: String,
    installed_version: String,
    candidate_version: Option<String>,
    rollback_version: Option<String>,
    held: bool,
    eligible: bool,
    index_updated_at: Option<u64>,
}

type Inventory = BTreeMap<String, Package>;

/// Oldest locally signed release timestamp, stable until index replacement.
fn index_time() -> Option<u64> {
    fs::read_dir(path("var/lib/apt/lists"))
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().as_encoded_bytes().ends_with(b"Release"))
        .filter_map(|entry| {
            entry
                .metadata()
                .ok()?
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()
        })
        .map(|duration| duration.as_secs())
        .min()
}

fn query(tool: &str, args: &[&str]) -> Result<String> {
    let result = checked(command(tool).args(args).output(), FAILURE)?;
    String::from_utf8(result.stdout).ok().ok_or(FAILURE)
}

fn newer(installed: &str, candidate: &str) -> Result<bool> {
    if installed == candidate {
        return Ok(false);
    }
    match command("dpkg")
        .args(["--compare-versions", installed, "lt", candidate])
        .output()
        .ok()
        .and_then(|o| o.status.code())
    {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(FAILURE),
    }
}

/// Use architecture-qualified queries. APT omits the architecture from
/// native and architecture-independent headers, and qualifies foreign ones.
fn candidates(rows: &mut Inventory) -> Result<()> {
    let native = query("dpkg", &["--print-architecture"])?;
    let keys = rows.keys().map(String::as_str).collect::<Vec<_>>();
    let mut policy = BTreeMap::new();
    let mut previous = BTreeMap::new();
    // With disk caches disabled each invocation rebuilds APT's policy
    // database. Group normal Pi inventories in a single invocation, while
    // bounding argv bytes (including the NULs and native pointer array).
    let mut remaining = keys.as_slice();
    while !remaining.is_empty() {
        let mut available = 64 * 1024;
        let count = remaining
            .iter()
            .take_while(|key| {
                let needed = key.len() + 1 + size_of::<usize>();
                if needed > available {
                    return false;
                }
                available -= needed;
                true
            })
            .count();
        if count == 0 {
            return Err(FAILURE);
        }
        let (chunk, tail) = remaining.split_at(count);
        remaining = tail;
        let mut args = vec![
            "-o",
            "Dir::Cache::pkgcache=",
            "-o",
            "Dir::Cache::srcpkgcache=",
            "policy",
        ];
        args.extend_from_slice(chunk);
        let text = query("apt-cache", &args)?;
        let mut heading = "";
        let mut older = false;
        for line in text.lines() {
            if let Some(version) = line.strip_prefix("  Candidate: ") {
                if version != "(none)" {
                    policy.insert(heading.to_owned(), version.to_owned());
                }
            } else if !line.starts_with(' ') {
                older = false;
                heading = line.strip_suffix(':').ok_or(FAILURE)?;
            } else if line.starts_with(" *** ") {
                older = true;
            } else if let Some(details) = line.strip_prefix("     ")
                && older
            {
                // APT lists versions newest first after the installed marker.
                // Source details have greater indentation than version rows.
                if let Some((version, priority)) = details.split_once(' ')
                    && !version.is_empty()
                    && priority.parse::<i32>().is_ok_and(|pin| pin > 0)
                {
                    previous.insert(heading.to_owned(), version.to_owned());
                    older = false;
                }
            }
        }
    }
    for package in rows.values_mut() {
        let bare = package.architecture == "all" || package.architecture == native.trim();
        if !package.held
            && let Some(version) = previous
                .get(&package.package_id)
                .or_else(|| previous.get(&package.name).filter(|_| bare))
        {
            validate(&package.package_id, version)?;
            package.rollback_version = Some(version.clone());
        }
        let candidate = policy
            .get(&package.package_id)
            .or_else(|| policy.get(&package.name).filter(|_| bare));
        if let Some(version) = candidate {
            validate(&package.package_id, version)?;
            package.eligible = !package.held && newer(&package.installed_version, version)?;
            package.candidate_version = Some(version.clone());
        }
    }
    Ok(())
}

fn installed() -> Result<Inventory> {
    let text = query(
        "dpkg-query",
        &[
            "-W",
            r"-f=${Package}\t${Architecture}\t${Version}\t${db:Status-Abbrev}\n",
        ],
    )?;
    let updated = index_time();
    let mut packages = BTreeMap::new();
    for line in text.lines() {
        let mut entries = line.split('\t');
        let [Some(name), Some(arch), Some(version), Some(status)] =
            std::array::from_fn(|_| entries.next())
        else {
            return Err(FAILURE);
        };
        if status.as_bytes().get(1) != Some(&b'i') {
            continue;
        }
        let id = format!("{name}:{arch}");
        validate(&id, version)?;
        packages.insert(
            id.clone(),
            Package {
                package_id: id,
                name: name.into(),
                architecture: arch.into(),
                installed_version: version.into(),
                candidate_version: None,
                rollback_version: None,
                held: status.starts_with('h'),
                eligible: false,
                index_updated_at: updated,
            },
        );
    }
    candidates(&mut packages)?;
    Ok(packages)
}

/// Sorted local inventory. This reads no network source and cannot update
/// APT caches. dpkg's selected state identifies holds, including multiarch.
pub fn inventory() -> Result<Value> {
    Ok(json!(installed()?.into_values().collect::<Vec<_>>()))
}

fn cache_path() -> std::path::PathBuf {
    path(crate::JOB_ROOT).join("packages.json")
}

fn publish(rows: &Inventory) -> Result<Value> {
    let value = json!(rows.values().collect::<Vec<_>>());
    crate::save(&cache_path(), &value)?;
    Ok(value)
}

/// Read the last complete scan even while an update is rebuilding APT lists.
pub fn cached_inventory() -> Result<Value> {
    crate::load(&cache_path()).or_else(|_| publish(&installed()?))
}

pub(super) fn refresh() -> Result<Value> {
    apt(&["update", "--error-on=any"])?;
    publish(&installed()?)?;
    Ok(json!({}))
}

fn audit() -> Result<()> {
    if !query("dpkg", &["--audit"])?.is_empty() {
        return Err("dpkg_interrupted");
    }
    Ok(())
}

fn apt(args: &[&str]) -> Result<()> {
    let output = command("apt-get")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .env("APT_LISTCHANGES_FRONTEND", "none")
        .env("UCF_FORCE_CONFFOLD", "1")
        .args([
            "-o",
            "Acquire::AllowInsecureRepositories=false",
            "-o",
            "Acquire::AllowDowngradeToInsecureRepositories=false",
            "-o",
            "APT::Get::AllowUnauthenticated=false",
            "-o",
            "APT::Get::allow-change-held-packages=false",
            "-o",
            "APT::Get::allow-remove-essential=false",
            "-o",
            "APT::Get::allow-downgrades=false",
            "-o",
            "Dpkg::Options::=--force-confold",
            "--no-remove",
            "--assume-yes",
        ])
        .args(args)
        .stdout(Stdio::null())
        .output()
        .ok()
        .ok_or(FAILURE)?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stderr);
    Err(
        if text.contains("Could not get lock")
            || text.contains("Unable to acquire")
            || text.contains("Unable to lock")
        {
            "package_lock"
        } else if text.contains("dpkg was interrupted") {
            "dpkg_interrupted"
        } else {
            FAILURE
        },
    )
}

/// Record exact target versions before any package changes. A worker lost
/// mid-upgrade can only claim versions that are now demonstrably installed.
pub(super) fn upgrade(
    request_id: Uuid,
    action: &str,
    selection: Option<(&str, &str)>,
) -> Result<Value> {
    audit()?;
    apt(&["update", "--error-on=any"])?;
    let packages = installed()?;
    publish(&packages)?;
    let rollback = action == "rollback_package";
    let mut targets = BTreeMap::new();
    if let Some((id, version)) = selection {
        let package = packages.get(id).ok_or("package_missing")?;
        if package.held {
            return Err("package_held");
        }
        let available = if rollback {
            &package.rollback_version
        } else {
            &package.candidate_version
        };
        if available.as_deref().ok_or("candidate_missing")? != version {
            return Err("candidate_changed");
        }
        if !rollback && !package.eligible {
            return Err("not_upgradable");
        }
        targets.insert(id, version);
    } else {
        for package in packages.values().filter(|p| p.eligible) {
            targets.insert(
                &package.package_id,
                package
                    .candidate_version
                    .as_deref()
                    .expect("eligible candidate"),
            );
        }
    }
    let before = json!({"targets":targets,"individual":selection.is_some()});
    record(request_id, action, before.clone())?;
    if let Some((id, version)) = selection {
        let target = format!("{id}={version}");
        if rollback {
            apt(&["install", "--only-upgrade", "--allow-downgrades", &target])?;
        } else {
            apt(&["install", "--only-upgrade", &target])?;
        }
    } else {
        apt(&["upgrade", "--with-new-pkgs"])?;
    }
    outcome(&before, false)
}

/// Keep held selections distinct from upgrades APT skipped for other reasons.
pub(super) fn outcome(before: &Value, recovering: bool) -> Result<Value> {
    audit()?;
    let packages = installed()?;
    publish(&packages)?;
    let held = packages
        .values()
        .filter(|p| p.held)
        .map(|p| p.package_id.as_str())
        .collect::<Vec<_>>();
    let targets: BTreeMap<String, String> = serde_json::from_value(before["targets"].clone())
        .ok()
        .ok_or(UNKNOWN)?;
    let mut skipped = Vec::new();
    for (id, version) in &targets {
        if packages.get(id).map(|p| &p.installed_version) != Some(version) {
            skipped.push(id);
        }
    }
    if recovering && (targets.is_empty() || !skipped.is_empty()) {
        return Err(UNKNOWN);
    }
    if before["individual"] == true && !skipped.is_empty() {
        return Err("package_unchanged");
    }
    Ok(
        json!({"held":held,"skipped":skipped,"reboot_required":path("run/reboot-required").exists()}),
    )
}

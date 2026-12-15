//! Encrypted standalone store backups and durable offline restore.
//!
//! Only the installed store helper reads or modifies the live configuration.
//! Archive I/O runs after that short-lived store owner's edit guard has gone.
use crate::Result;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, chown},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zeroize::Zeroizing;

mod bundle;
#[cfg(test)]
mod tests;

const DAMAGED: &str = "invalid_archive";
const STORAGE: &str = "staging_unavailable";
const LIMIT: &str = "archive_limit";

fn storage<T>(value: std::io::Result<T>) -> Result<T> {
    value.map_err(|_| STORAGE)
}

fn require(condition: bool, error: &'static str) -> Result<()> {
    condition.then_some(()).ok_or(error)
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "random_unavailable")?;
    Ok(bytes)
}

fn cipher(key: &[u8; 32]) -> Result<aead::LessSafeKey> {
    aead::UnboundKey::new(&aead::CHACHA20_POLY1305, key)
        .map(aead::LessSafeKey::new)
        .map_err(|_| DAMAGED)
}

/// Seal one purpose-bound message with a new independent nonce.
fn seal(key: &[u8; 32], binding: &[u8], mut data: Vec<u8>) -> Result<Vec<u8>> {
    let nonce = random()?;
    cipher(key)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(binding),
            &mut data,
        )
        .map_err(|_| DAMAGED)?;
    data.extend_from_slice(&nonce);
    Ok(data)
}

fn open(key: &[u8; 32], binding: &[u8], data: Vec<u8>) -> Result<Zeroizing<Vec<u8>>> {
    let mut data = Zeroizing::new(data);
    let end = data.len().checked_sub(aead::NONCE_LEN).ok_or(DAMAGED)?;
    let nonce = aead::Nonce::try_assume_unique_for_key(&data[end..]).map_err(|_| DAMAGED)?;
    let len = cipher(key)?
        .open_in_place(nonce, aead::Aad::from(binding), &mut data[..end])
        .map_err(|_| DAMAGED)?
        .len();
    data.truncate(len);
    Ok(data)
}

use crate::{
    JOB_ROOT,
    destination::{self, Lease},
    system,
};
use serde::{Deserialize, Serialize};
use std::{
    process::{Command, Output},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

mod recovery;
mod restore;
pub use recovery::recovery_cli;

const MAX_SIZE: usize = 72 << 20;
const MISSING: &str = "missing_key";
const BACKUP_KEY: &str = "rpt-advanced.backup-key";
const PREFIX: &str = "rpt-advanced.aead.";
const UNAVAILABLE: &str = "store_unavailable";
const RETRY: &str = "store_busy";
const RECOVERY: &str = "recovery_required";
const SERVICE: &str = "rpt_advanced.service.json";

/// Fixed root-worker dependencies. No path or command crosses the API boundary.
struct Host<'a> {
    config: &'a Path,
    state: &'a Path,
    stages: &'a Path,
    credentials: Option<PathBuf>,
    run: &'a dyn Fn(&mut Command) -> std::io::Result<Output>,
    active: &'a dyn Fn() -> Result<Uuid>,
    mount: &'a dyn Fn() -> Result<Lease>,
    stop: &'a dyn Fn() -> Result<()>,
    resume: &'a dyn Fn() -> Result<()>,
    start: &'a dyn Fn(Uuid) -> Result<String>,
}

fn appliance() -> Host<'static> {
    let host = Host {
        config: Path::new("/etc/rpt_advanced"),
        state: Path::new(JOB_ROOT),
        stages: Path::new("/var/lib/rpt-advanced-management-store"),
        credentials: std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from),
        run: &Command::output,
        active: &system::active_revision,
        mount: &destination::acquire,
        stop: &system::stop,
        resume: &system::resume,
        start: &system::start,
    };
    // Unit tests must never inspect a live appliance's configuration or keys.
    #[cfg(test)]
    let host = Host {
        config: Path::new("/proc/self/-management-fixture"),
        state: Path::new("/proc/self/-management-fixture"),
        credentials: None,
        ..host
    };
    host
}

/// Capture the exact running graph without stopping the controller.
pub fn backup(request_id: Uuid, trigger: &str) -> Result<Value> {
    appliance().backup(request_id, trigger)
}
/// List only bound, verified completed objects on the selected destination.
pub fn inventory() -> Result<Value> {
    appliance().inventory()
}
/// Perform an offline install and require activation at the new revision.
pub fn restore(request_id: Uuid, backup_id: Uuid, destination_id: Uuid) -> Result<Value> {
    appliance().restore(request_id, backup_id, destination_id)
}
/// Boot gate runs before the controller and never tries to start it.
pub fn recover() -> Result<Value> {
    appliance().recover()
}
/// A separate boot job checks activation once the controller can start.
pub fn finish_recovery() -> Result<Value> {
    appliance().finish()
}

#[derive(Deserialize, Serialize, PartialEq)]
struct Store {
    store_uuid: Uuid,
    store_path: PathBuf,
    write_key_id: String,
}

fn valid_key(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

fn key_names(directory: &Path, write_id: &str) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in storage(fs::read_dir(directory))? {
        let name = storage(entry)?
            .file_name()
            .into_string()
            .map_err(|_| MISSING)?;
        if let Some(id) = name.strip_prefix(PREFIX) {
            require(valid_key(id) && names.len() < 128, MISSING)?;
            names.push(name);
        }
    }
    require(names.contains(&format!("{PREFIX}{write_id}")), MISSING)?;
    names.sort();
    Ok(names)
}

fn read_key(path: &Path) -> Result<Zeroizing<[u8; 32]>> {
    let mut key = Zeroizing::new([0; 32]);
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| MISSING)?;
    let metadata = storage(file.metadata())?;
    require(metadata.is_file() && metadata.len() == 32, MISSING)?;
    file.read_exact(key.as_mut()).map_err(|_| MISSING)?;
    Ok(key)
}

/// On success the descriptor returns only bounded public summaries.
fn summary(output: Output) -> Result<Value> {
    let result: Value = serde_json::from_slice(&output.stdout).map_err(|_| UNAVAILABLE)?;
    if output.status.success() {
        return Ok(result);
    }
    Err(match result["error"].as_str() {
        Some("conflict") => RETRY,
        Some("wrong_store") => "wrong_store",
        Some("secrets_unavailable") => MISSING,
        Some("external_edit") => "external_edit",
        Some("invalid_graph") => "invalid_graph",
        _ => UNAVAILABLE,
    })
}

/// Fresh private directories are removed on all preflight failures. Once an
/// intent is durable only successful activation can retire its source trees.
struct Stage(Option<PathBuf>);
impl Stage {
    fn create(parent: &Path, owner: u32) -> Result<Self> {
        let path = parent.join(Uuid::new_v4().to_string());
        storage(fs::DirBuilder::new().mode(0o700).create(&path))?;
        let stage = Self(Some(path.clone()));
        storage(chown(&path, Some(owner), None))?;
        storage(File::open(parent))?
            .sync_all()
            .map_err(|_| STORAGE)?;
        Ok(stage)
    }
    fn path(&self) -> &Path {
        self.0.as_deref().expect("live staging directory")
    }
    fn retain(&mut self) {
        self.0.take();
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// The completion record contains no store secrets. Its public fields are
/// authenticated as AEAD associated data. A missing record is never inferred.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    format: u8,
    destination_id: Uuid,
    backup_id: Uuid,
    request_id: Uuid,
    revision: Uuid,
    created_at: u64,
    trigger: String,
}
impl Binding {
    fn aad(&self) -> Vec<u8> {
        json!(self).to_string().into_bytes()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    binding: Binding,
    sha256: String,
    size: usize,
}
impl Record {
    fn public(&self) -> Value {
        let mut value = json!(&self.binding);
        value["size"] = json!(self.size);
        value
    }
}

fn digest(bytes: &[u8]) -> String {
    use ring::digest::{SHA256, digest};
    use std::fmt::Write;
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .fold(String::new(), |mut v, b| {
            write!(&mut v, "{b:02x}").expect("format digest");
            v
        })
}

fn fetch(target: &Lease, id: Uuid, key: &[u8; 32]) -> Result<(Record, Zeroizing<Vec<u8>>)> {
    let raw = target.read(&format!("{id}.json"), 4096)?;
    let record: Record = serde_json::from_slice(&raw).map_err(|_| DAMAGED)?;
    require(
        record.binding.format == 1
            && record.binding.destination_id == target.id()
            && record.binding.backup_id == id,
        DAMAGED,
    )?;
    let ciphertext = target.read(&format!("{id}.rpt"), MAX_SIZE)?;
    require(
        record.size == ciphertext.len() && record.sha256 == digest(&ciphertext),
        DAMAGED,
    )?;
    let message = open(key, &record.binding.aad(), ciphertext)?;
    Ok((record, message))
}

impl Host<'_> {
    fn store(&self) -> Result<Store> {
        let info: Store = serde_json::from_value(crate::load(&self.config.join(SERVICE))?)
            .map_err(|_| UNAVAILABLE)?;
        require(
            info.store_path.is_absolute() && valid_key(&info.write_key_id),
            UNAVAILABLE,
        )?;
        Ok(info)
    }

    fn key(&self) -> Result<Zeroizing<[u8; 32]>> {
        read_key(&self.credentials.as_ref().ok_or(MISSING)?.join(BACKUP_KEY))
    }

    /// Use the same systemd-run pattern as image first boot. PID 1 delivers
    /// only store keys to the controller UID, never the archive key.
    fn helper(&self, store: &Store, verb: &str, root: &Path, extra: &[&str]) -> Result<Value> {
        let mut run = Command::new("/usr/bin/systemd-run");
        run.args([
            "--quiet",
            "--wait",
            "--pipe",
            "--collect",
            "--expand-environment=no",
            "-p",
            "User=rpt-advanced",
            "-p",
            "UMask=0077",
            "-p",
            "NoNewPrivileges=yes",
            "-p",
            "RuntimeMaxSec=120s",
        ]);
        let keys = self.config.join("image-credentials");
        for name in key_names(&keys, &store.write_key_id)? {
            run.args([
                "-p",
                &format!("LoadCredential={name}:{}", keys.join(&name).display()),
            ]);
        }
        run.args(["--", "/usr/bin/rpt-advanced-store", verb])
            .arg(root)
            .arg(store.store_uuid.to_string())
            .args(extra);
        summary((self.run)(&mut run).map_err(|_| UNAVAILABLE)?)
    }

    fn capture(&self, store: &Store, dest: &Path) -> Result<Value> {
        let path = dest.to_str().ok_or(STORAGE)?;
        for delay in [0, 50, 150] {
            std::thread::sleep(Duration::from_millis(delay));
            match self.helper(store, "backup", &store.store_path, &[path]) {
                Err(RETRY) => continue,
                result => return result,
            }
        }
        Err(RETRY)
    }

    fn backup(&self, request_id: Uuid, trigger: &str) -> Result<Value> {
        require(matches!(trigger, "manual" | "scheduled"), "invalid_trigger")?;
        let store = self.store()?;
        let key = self.key()?;
        let target = (self.mount)()?;
        let stage = Stage::create(self.stages, storage(fs::metadata(&store.store_path))?.uid())?;
        let revision = (self.active)()?;
        let captured = self.capture(&store, stage.path())?;
        let expected = revision.to_string();
        require(
            captured["desired_revision"] == expected
                && captured["last_known_good_revision"] == expected
                && (self.active)()? == revision,
            "activation_conflict",
        )?;
        let id = Uuid::new_v4();
        let binding = Binding {
            format: 1,
            backup_id: id,
            destination_id: target.id(),
            request_id,
            revision,
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| UNAVAILABLE)?
                .as_secs(),
            trigger: trigger.into(),
        };
        let bytes = bundle::pack(stage.path(), store.store_uuid, &captured)?;
        let ciphertext = seal(&key, &binding.aad(), bytes)?;
        require(ciphertext.len() <= MAX_SIZE, LIMIT)?;
        let record = Record {
            binding,
            sha256: digest(&ciphertext),
            size: ciphertext.len(),
        };
        // A destination publication verifies exact bytes on the backing
        // provider before it returns. The completion record is always last.
        target.publish(&format!("{id}.rpt"), &ciphertext)?;
        target.publish(&format!("{id}.json"), json!(record).to_string().as_bytes())?;
        Ok(record.public())
    }

    fn inventory(&self) -> Result<Value> {
        let key = self.key()?;
        let target = (self.mount)()?;
        let mut verified = Vec::new();
        for id in target.records()? {
            match fetch(&target, id, &key) {
                Ok((record, _)) => verified.push(record.public()),
                // An incomplete or corrupt pair does not invalidate its neighbors.
                Err(DAMAGED | "invalid_backup") => continue,
                // Never represent a failed provider read as an empty inventory.
                Err(error) => return Err(error),
            }
        }
        Ok(Value::Array(verified))
    }
}

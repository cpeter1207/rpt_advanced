//! Fixed backup providers. Only the isolated root job touches mounts and profile files.
use crate::{JOB_ROOT, Result, load, save};
use ring::digest::{SHA256, digest};
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

mod lease;
pub use lease::Lease;
#[cfg(test)]
mod tests;

const MOUNT: &str = "/mnt/rpt-advanced-backups";
const PROFILES: &str = "/etc/rpt-advanced-management/profiles";
const NATIVE: &str = r"mnt-rpt\x2dadvanced\x2dbackups.mount";
const CLOUD: &str = "rpt-advanced-backup-cloud.service";
const OFFLINE: &str = "destination_unavailable";
const PROFILE: &str = "profile_unavailable";
const BUSY: &str = "busy";
const INVALID: &str = "invalid_destination";

/// Exact provider fields allowed at the privilege boundary.
#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Target {
    Local {},
    Nfs {
        server: String,
        path: String,
    },
    Smb {
        server: String,
        share: String,
        profile: String,
    },
    Onedrive {
        profile: String,
        #[serde(default)]
        path: String,
    },
    Dropbox {
        profile: String,
        #[serde(default)]
        path: String,
    },
    GoogleDrive {
        profile: String,
        #[serde(default)]
        path: String,
    },
}

fn label(s: &str) -> bool {
    s.len() <= 63
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !s.ends_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn component(s: &str) -> bool {
    s.len() <= 128
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn relative(path: &str) -> bool {
    path.len() <= 512 && (path.is_empty() || path.split('/').all(component))
}

fn server_name(name: &str) -> bool {
    name.len() <= 253 && name.split('.').all(label)
}

impl Target {
    fn parse(config: &Value) -> Result<Self> {
        let target: Self = serde_json::from_value(config.clone()).map_err(|_| INVALID)?;
        let valid = match &target {
            Self::Local {} => true,
            Self::Nfs { server, path } => {
                server_name(server) && path.strip_prefix('/').is_some_and(relative)
            }
            Self::Smb {
                server,
                share,
                profile,
            } => server_name(server) && component(share) && component(profile),
            Self::Onedrive { profile, path }
            | Self::Dropbox { profile, path }
            | Self::GoogleDrive { profile, path } => component(profile) && relative(path),
        };
        valid.then_some(target).ok_or(INVALID)
    }
}

/// Validate the public shape without inspecting private credentials.
pub fn validate(config: &Value) -> Result<()> {
    Target::parse(config).map(drop)
}

/// Resolve an identity for a queued switch before the worker receives it.
/// Omitted and empty cloud paths identify the same directory.
pub fn id(config: &Value) -> Result<Uuid> {
    Target::parse(config).map(|t| t.id())
}

fn command(path: &Path) -> Command {
    let mut command = Command::new(path);
    // Tests run scripts through a stable interpreter so concurrent fork cannot
    // transiently hold their freshly written executable text open for writing.
    #[cfg(test)]
    {
        let script = std::mem::replace(&mut command, Command::new("/bin/sh"));
        command.arg(script.get_program());
    }
    command
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn io<T>(v: std::io::Result<T>) -> Result<T> {
    v.map_err(|_| OFFLINE)
}

impl Target {
    /// The configuration hash survives deselection, reboot and replacement media.
    fn id(&self) -> Uuid {
        // Serialize the typed fields in declaration order, independent of map feature flags.
        let hash = digest(&SHA256, &serde_json::to_vec(self).unwrap());
        uuid::Builder::from_custom_bytes(hash.as_ref()[..16].try_into().unwrap()).into_uuid()
    }
    fn cloud(&self) -> Option<(&str, &str, &str)> {
        match self {
            Self::Onedrive { profile, path } => Some(("onedrive", profile, path)),
            Self::Dropbox { profile, path } => Some(("dropbox", profile, path)),
            Self::GoogleDrive { profile, path } => Some(("google_drive", profile, path)),
            _ => None,
        }
    }
    fn unit(&self) -> &'static str {
        if self.cloud().is_some() {
            CLOUD
        } else {
            NATIVE
        }
    }
    fn source(&self) -> String {
        match self {
            Self::Local {} => format!("{JOB_ROOT}/backups"),
            Self::Nfs { server, path } => format!("{server}:{path}"),
            Self::Smb { server, share, .. } => format!("//{server}/{share}"),
            _ => format!("rpt-{}", self.id()),
        }
    }
    fn accepts(&self, mount: &Mount) -> bool {
        let kind = mount.kind.as_str();
        match self {
            Self::Local {} => true, // The pinned directory must have the same device and inode.
            Self::Nfs { .. } => matches!(kind, "nfs" | "nfs4") && self.source() == mount.source,
            Self::Smb { .. } => kind == "cifs" && self.source() == mount.source,
            _ => kind == "fuse.rclone" && self.source() == mount.source,
        }
    }
    /// Unit text contains only validated provider fields and private profile paths.
    fn unit_text(&self) -> String {
        let source = self.source();
        if let Some((kind, profile, path)) = self.cloud() {
            return format!(
                "[Service]\nType=notify\nStandardOutput=null\nStandardError=null\nUMask=0077\nTimeoutStartSec=45s\nTimeoutStopSec=30s\n\
                ExecStart=/usr/bin/rclone mount {profile}:{path} {MOUNT} --config {PROFILES}/{kind}/{profile}.conf \
                --devname {source} --file-perms 0600 --dir-perms 0700 --default-permissions --vfs-cache-mode off \
                --ask-password=false --immutable --timeout 20s --contimeout 10s --retries 2 --low-level-retries 2 --log-level ERROR\n\
                ExecStartPost=/usr/bin/mount -o remount,bind,nosuid,nodev,noexec {MOUNT}\n"
            );
        }
        let (kind, options) = match self {
            Self::Nfs { .. } => ("nfs", "vers=4,hard,timeo=100,retrans=2".to_owned()),
            Self::Smb { profile, .. } => (
                "cifs",
                format!(
                    "vers=3.1.1,seal,dir_mode=0700,file_mode=0600,credentials={PROFILES}/smb/{profile}.conf"
                ),
            ),
            _ => ("none", "bind".to_owned()),
        };
        format!(
            "[Mount]\nWhat={source}\nWhere={MOUNT}\nDirectoryMode=0000\nReadWriteOnly=yes\nType={kind}\nOptions=nodev,nosuid,noexec,{options}\nTimeoutSec=45s\n"
        )
    }
}

/// Compare boot, mount ID and source together before trusting a previous observation.
#[derive(Deserialize, Serialize, PartialEq)]
struct Mount {
    boot: String,
    id: u64,
    kind: String,
    source: String,
}

#[derive(Deserialize, Serialize)]
struct Selection {
    selected: Value,
    active: Option<Mount>,
    pending: Option<Value>,
    failed: bool,
}

/// Close-on-exec alone leaves a small window where concurrent child creation
/// keeps a released flock alive. Explicitly unlock the open file description.
struct Guard(File);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = flock(&self.0, FlockOperation::Unlock);
    }
}

struct Host {
    root: PathBuf,
}

impl Host {
    fn path(&self, absolute: &str) -> PathBuf {
        self.root.join(absolute.trim_start_matches('/'))
    }

    fn state(&self, name: &str) -> PathBuf {
        self.path(JOB_ROOT).join(name)
    }

    fn selection(&self) -> Result<Selection> {
        let p = self.state("destination.json");
        if !io(p.try_exists())? {
            return Ok(Selection {
                selected: json!({"kind":"local"}),
                active: None,
                pending: None,
                failed: false,
            });
        }
        serde_json::from_value(load(&p)?).map_err(|_| "storage")
    }

    fn commit(&self, s: &Selection) -> Result<()> {
        save(&self.state("destination.json"), &json!(s))
    }

    fn lock(&self, how: FlockOperation) -> Result<Guard> {
        let lock = io(OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.state("destination.lock")))?;
        flock(&lock, how).map_err(|_| BUSY)?;
        Ok(Guard(lock))
    }

    fn mount(&self) -> Result<Option<Mount>> {
        let info = io(fs::read_to_string(self.path("/proc/self/mountinfo")))?;
        let mut matches = info
            .lines()
            .filter(|l| l.split_whitespace().nth(4) == Some(MOUNT));
        let Some(line) = matches.next() else {
            return Ok(None);
        };
        // Multiple stacked mounts or an unexpected VFS policy require manual intervention.
        let (left, right) = line.split_once(" - ").ok_or(OFFLINE)?;
        let mut fields = left.split_whitespace();
        let id = fields.next().and_then(|s| s.parse().ok()).ok_or(OFFLINE)?;
        let flags = fields.nth(4).ok_or(OFFLINE)?;
        if matches.next().is_some()
            || !["rw", "nodev", "nosuid", "noexec"]
                .iter()
                .all(|want| flags.split(',').any(|v| v == *want))
        {
            return Err(OFFLINE);
        }
        let mut fs = right.split_whitespace();
        Ok(Some(Mount {
            boot: io(fs::read_to_string(
                self.path("/proc/sys/kernel/random/boot_id"),
            ))?,
            id,
            kind: fs.next().ok_or(OFFLINE)?.to_owned(),
            source: fs.next().ok_or(OFFLINE)?.to_owned(),
        }))
    }

    fn approved(&self, target: &Target) -> Result<()> {
        if let Target::Smb {
            profile,
            server,
            share,
        } = target
        {
            let dir = self.path(PROFILES).join("smb");
            let binding = load(&dir.join(format!("{profile}.json"))).map_err(|_| PROFILE)?;
            if binding != json!({"server":server,"share":share})
                || !private(&dir.join(format!("{profile}.conf")))
            {
                return Err(PROFILE);
            }
        }
        if let Some((kind, profile, _)) = target.cloud() {
            private(
                &self
                    .path(PROFILES)
                    .join(kind)
                    .join(format!("{profile}.conf")),
            )
            .then_some(())
            .ok_or(PROFILE)?;
        }
        Ok(())
    }

    fn profiles(&self) -> Vec<Value> {
        let mut profiles = Vec::new();
        for kind in ["smb", "onedrive", "dropbox", "google_drive"] {
            let dir = self.path(PROFILES).join(kind);
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = entry.file_name();
                if let Some(profile) = name.to_str().and_then(|n| n.strip_suffix(".conf"))
                    && component(profile)
                    && private(&entry.path())
                {
                    profiles.push(json!({"kind":kind,"profile":profile}));
                }
            }
        }
        profiles.sort_by_cached_key(Value::to_string);
        profiles
    }

    /// Local state only. Never stat a network path from discovery.
    fn status(&self) -> Result<Value> {
        let s = self.selection()?;
        let target = Target::parse(&s.selected)?;
        let selected = target.id();
        let requested = id(s.pending.as_ref().unwrap_or(&s.selected))?;
        let mounted = self
            .mount()
            .ok()
            .flatten()
            .filter(|m| s.active.as_ref() == Some(m));
        let ready = mounted.is_some()
            && s.pending.is_none()
            && self.approved(&target).is_ok()
            && !io(self.state("destination.unavailable").try_exists())?;
        let active = mounted.as_ref().map(|_| selected);
        Ok(json!({"configuration":s.selected,"status":{
            "destination_id":selected,"active_destination_id":active,"requested_destination_id":requested,
            "ready":ready,"mount_id":mounted.map(|m|m.id),
            "pending":s.pending.is_some(),"error":s.failed.then_some("switch_failed"),
            "profiles":self.profiles()
        }}))
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<()> {
        io(command(&self.path(program))
            .args(args)
            .stdout(Stdio::null())
            .status())?
        .success()
        .then_some(())
        .ok_or(OFFLINE)
    }

    fn start(&self, target: &Target) -> Result<Mount> {
        self.approved(target)?;
        if matches!(target, Target::Local {}) {
            io(fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(self.state("backups")))?;
        }
        let units = self.path("/run/systemd/system");
        let temp = units.join(".rpt-advanced-backups.tmp");
        io(fs::write(&temp, target.unit_text()))?;
        io(fs::rename(temp, units.join(target.unit())))?;
        self.run("/usr/bin/systemctl", &["daemon-reload"])?;
        self.run("/usr/bin/systemctl", &["start", target.unit()])?;
        self.mount()?.ok_or(OFFLINE)
    }

    fn stop(&self, target: &Target, mount: &Mount) -> Result<()> {
        self.pin(target, mount)?;
        if target.cloud().is_some() {
            self.run("/usr/bin/fusermount3", &["-u", MOUNT])
                .map_err(|_| BUSY)?;
        }
        self.run("/usr/bin/systemctl", &["stop", target.unit()])
            .map_err(|_| BUSY)?;
        self.mount()?.is_none().then_some(()).ok_or(BUSY)
    }

    /// Match the directory FD to mountinfo; losing a mount never exposes its underlay for writes.
    fn pin(&self, target: &Target, mount: &Mount) -> Result<File> {
        use rustix::fs::{AtFlags, StatxFlags, statx};
        target.accepts(mount).then_some(()).ok_or(OFFLINE)?;
        let directory = io(OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(self.path(MOUNT)))?;
        let st =
            statx(&directory, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID).map_err(|_| OFFLINE)?;
        if st.stx_mnt_id != mount.id {
            return Err(OFFLINE);
        }
        if matches!(target, Target::Local {}) {
            let local = io(fs::metadata(self.state("backups")))?;
            let fd = io(directory.metadata())?;
            if (local.dev(), local.ino()) != (fd.dev(), fd.ino()) {
                return Err(OFFLINE);
            }
        }
        Ok(directory)
    }

    fn probe(&self, target: &Target, mount: Mount) -> Result<Mount> {
        let directory = self.pin(target, &mount)?;
        lease::probe(self, target, &directory)?;
        (self.mount()?.as_ref() == Some(&mount))
            .then_some(())
            .ok_or(OFFLINE)?;
        let _ = fs::remove_file(self.state("destination.unavailable"));
        Ok(mount)
    }

    /// Restore the last committed choice, even if the switching job died after mounting a candidate.
    fn rollback(&self, s: &Selection) -> Result<Mount> {
        let old = Target::parse(&s.selected)?;
        if let Some(current) = self.mount()? {
            if s.active.as_ref() == Some(&current) {
                return self.probe(&old, current);
            }
            let candidate = Target::parse(s.pending.as_ref().unwrap_or(&s.selected))?;
            self.stop(&candidate, &current)?;
        }
        self.probe(&old, self.start(&old)?)
    }

    /// An omitted target reconciles a prior interruption. Commit success only
    /// after pinning the new mount and verifying a provider round trip.
    fn change(&self, change: Option<&Value>) -> Result<Value> {
        let _guard = self.lock(FlockOperation::NonBlockingLockExclusive)?;
        let mut s = self.selection()?;
        let mut result = Ok(());
        if let Some(config) = change {
            if s.pending.is_some() {
                return Err(BUSY);
            }
            let next = Target::parse(config)?;
            self.approved(&next)?;
            s.pending = Some(config.clone());
            self.commit(&s)?;
            let attempt = || {
                if let Some(current) = self.mount()? {
                    if s.active.as_ref() != Some(&current) {
                        return Err(BUSY);
                    }
                    self.stop(&Target::parse(&s.selected)?, &current)?;
                }
                self.probe(&next, self.start(&next)?)
            };
            match attempt() {
                Ok(mount) => {
                    s.selected = config.clone();
                    s.active = Some(mount);
                    s.failed = false;
                }
                Err(e) => result = Err(e),
            }
        }
        if change.is_none() || result.is_err() {
            s.failed = s.pending.is_some();
            let Ok(restored) = self.rollback(&s) else {
                // Keep the identity of an offline prior mount: the next switch
                // must be able to unmount it. Reserve only an unresolved candidate.
                let mounted = self.mount()?;
                if mounted.is_none() || mounted == s.active {
                    s.pending = None;
                    s.active = mounted;
                }
                io(File::create(self.state("destination.unavailable")))?;
                self.commit(&s)?;
                return Err(OFFLINE);
            };
            s.active = Some(restored);
        }
        s.pending = None;
        self.commit(&s)?;
        result?;
        self.status()
    }
}

/// Provisioned profiles are private files owned by the job account.
fn private(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| private_profile(&m, rustix::process::geteuid().as_raw()))
}

fn private_profile(m: &fs::Metadata, owner: u32) -> bool {
    m.is_file() && m.uid() == owner && m.mode() & 0o077 == 0
}

fn anchored(dir: &File) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn appliance() -> Host {
    Host {
        #[cfg(test)]
        root: tests::root(),
        #[cfg(not(test))]
        root: PathBuf::from("/"),
    }
}

/// Return configured and active IDs without contacting the storage provider.
pub fn status() -> Result<Value> {
    appliance().status()
}

/// Durably reserve a target, then switch under the exclusive destination lock.
pub fn switch(config: &Value) -> Result<Value> {
    appliance().change(Some(config))
}

/// Reconcile after reboot or interrupted switch before admitting provider I/O.
pub fn recover() -> Result<Value> {
    appliance().change(None)
}

/// Acquire a nonblocking shared lease held until the caller finishes all I/O.
pub fn acquire() -> Result<Lease> {
    appliance().acquire()
}

#[cfg(test)]
pub(crate) fn test_lease(directory: &Path, id: Uuid) -> Lease {
    Lease::fixture(directory, id)
}

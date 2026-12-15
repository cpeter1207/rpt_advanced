//! Pins the actual mount and prevents switching during publication or restore.
use super::*;
use std::io::{Read, Write};

const BAD: &str = "invalid_backup";
const MAX_ARCHIVES: usize = 4096;

/// A descriptor-bound handle remains on the selected filesystem even if it is detached.
pub struct Lease {
    directory: File,
    id: Uuid,
    check: Box<dyn Fn() -> Result<()>>,
    remote: Option<Remote>,
    unavailable: PathBuf,
    // Release the shared lock after the directory FD is closed.
    _guard: Guard,
}

struct Remote {
    command: PathBuf,
    config: PathBuf,
    remote: String,
}

impl Host {
    fn remote(&self, target: &Target) -> Option<Remote> {
        target.cloud().map(|(kind, profile, path)| Remote {
            command: self.path("/usr/bin/rclone"),
            config: self
                .path(PROFILES)
                .join(kind)
                .join(format!("{profile}.conf")),
            remote: format!("{profile}:{path}"),
        })
    }

    pub(super) fn acquire(&self) -> Result<Lease> {
        let guard = self.lock(FlockOperation::NonBlockingLockShared)?;
        let s = self.selection()?;
        if s.pending.is_some() {
            return Err(BUSY);
        }
        let target = Target::parse(&s.selected)?;
        self.approved(&target)?;
        let mount = s.active.ok_or(OFFLINE)?;
        (self.mount()?.as_ref() == Some(&mount))
            .then_some(())
            .ok_or(OFFLINE)?;
        let directory = self.pin(&target, &mount)?;
        let host = Host {
            root: self.root.clone(),
        };
        let check = move || {
            (host.mount()?.as_ref() == Some(&mount))
                .then_some(())
                .ok_or(OFFLINE)
        };
        check()?;
        Ok(Lease {
            _guard: guard,
            unavailable: self.state("destination.unavailable"),
            directory,
            id: target.id(),
            check: Box::new(check),
            remote: self.remote(&target),
        })
    }
}

/// Only a canonical backup filename is permitted beneath the pinned directory.
fn backup_name(name: &str) -> Result<()> {
    let (id, suffix) = name.split_once('.').ok_or(BAD)?;
    let canonical = Uuid::parse_str(id).map_err(|_| BAD)?.to_string();
    (id == canonical && matches!(suffix, "rpt" | "json"))
        .then_some(())
        .ok_or(BAD)
}

/// Keep storage exhaustion distinct from connectivity failures.
pub(super) fn storage(err: std::io::Error) -> &'static str {
    match err.raw_os_error() {
        Some(libc::ENOSPC | libc::EDQUOT) => "destination_full",
        _ => OFFLINE,
    }
}

fn create(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(storage)?;
    file.write_all(data).map_err(storage)?;
    file.sync_all().map_err(storage)
}

impl Lease {
    #[cfg(test)]
    pub(super) fn fixture(directory: &Path, id: Uuid) -> Self {
        let unavailable = directory.join("destination.unavailable");
        let directory = File::open(directory).unwrap();
        Self {
            _guard: Guard(directory.try_clone().unwrap()),
            directory,
            id,
            check: Box::new(|| Ok(())),
            remote: None,
            unavailable,
        }
    }

    /// ID recorded in each authenticated backup and receipt.
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// Only regular, canonical completion records are candidates for the archive verifier.
    pub fn records(&self) -> Result<Vec<Uuid>> {
        (self.check)()?;
        let mut records = Vec::new();
        for entry in io(fs::read_dir(anchored(&self.directory)))? {
            let entry = io(entry)?;
            let name = entry.file_name();
            if let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".json"))
                && let Ok(uuid) = Uuid::parse_str(id)
                && uuid.to_string() == id
                && io(entry.file_type())?.is_file()
            {
                if records.len() == MAX_ARCHIVES {
                    return Err("too_many_backups");
                }
                records.push(uuid);
            }
        }
        records.sort_unstable();
        (self.check)()?;
        Ok(records)
    }

    /// Bypass the FUSE cache for every cloud read, including completion confirmation.
    pub fn read(&self, name: &str, limit: usize) -> Result<Vec<u8>> {
        backup_name(name)?;
        (self.check)()?;
        let bytes = self.observe(fetch(&self.directory, self.remote.as_ref(), name, limit))?;
        (self.check)()?;
        Ok(bytes)
    }

    // A failed remote call can leave a mount visible. Report that loss through
    // local metadata, without involving the backend in status requests.
    fn observe<T>(&self, result: Result<T>) -> Result<T> {
        match &result {
            Err(OFFLINE | "destination_full") => {
                let _ = File::create(&self.unavailable);
            }
            Ok(_) => {
                let _ = fs::remove_file(&self.unavailable);
            }
            _ => {}
        }
        result
    }

    fn native(&self, name: &str, data: &[u8]) -> Result<()> {
        use rustix::fs::{RenameFlags, renameat_with};
        let root = anchored(&self.directory);
        let stage = format!(".{}.stage", Uuid::new_v4());
        let tmp = root.join(&stage);
        let install = || {
            create(&tmp, data)?;
            // NFS servers without RENAME_NOREPLACE can still create exclusive hard links.
            renameat_with(
                &self.directory,
                &stage,
                &self.directory,
                name,
                RenameFlags::NOREPLACE,
            )
            .or_else(|_| fs::hard_link(&tmp, root.join(name)))
            .map_err(storage)?;
            Ok(())
        };
        let result = install();
        let _ = fs::remove_file(tmp);
        result?;
        self.directory.sync_all().map_err(storage)
    }

    /// Publish only after an exact-size readback matches every byte.
    pub fn publish(&self, name: &str, data: &[u8]) -> Result<()> {
        backup_name(name)?;
        (self.check)()?;
        if self.remote.is_some() {
            self.observe(create(&anchored(&self.directory).join(name), data))?;
        } else {
            self.observe(self.native(name, data))?;
        }
        self.observe(verify(&self.directory, self.remote.as_ref(), name, data))?;
        (self.check)()
    }
}

/// Require an actual write and readback from the chosen provider before commit.
pub(super) fn probe(host: &Host, target: &Target, directory: &File) -> Result<()> {
    let name = format!(".{}.probe", Uuid::new_v4());
    let path = anchored(directory).join(&name);
    let token = Uuid::new_v4();
    create(&path, token.as_bytes())?;
    let result = verify(
        directory,
        host.remote(target).as_ref(),
        &name,
        token.as_bytes(),
    );
    io(fs::remove_file(path))?;
    result
}

fn verify(directory: &File, remote: Option<&Remote>, name: &str, data: &[u8]) -> Result<()> {
    let check = || {
        let bytes = fetch(directory, remote, name, data.len())?;
        (bytes == data).then_some(()).ok_or("verification_failed")
    };
    // A successful FUSE close can precede backend visibility.
    if remote.is_some() {
        for _ in 0..2 {
            if check().is_ok() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
    check()
}

fn fetch(directory: &File, remote: Option<&Remote>, name: &str, limit: usize) -> Result<Vec<u8>> {
    let count = limit.saturating_add(1);
    let bytes = if let Some(remote) = remote {
        let separator = if remote.remote.ends_with(':') {
            ""
        } else {
            "/"
        };
        let object = format!("{}{separator}{name}", remote.remote);
        let mut child = io(command(&remote.command)
            .arg("cat")
            .arg(object)
            .arg("--config")
            .arg(&remote.config)
            .args([
                "--count",
                &count.to_string(),
                "--contimeout",
                "10s",
                "--timeout",
                "20s",
                "--retries",
                "2",
                "--low-level-retries",
                "2",
            ])
            .arg("--ask-password=false")
            .stdout(Stdio::piped())
            .spawn())?;
        let mut bytes = Vec::new();
        // The process can emit more than --count for a remote directory.
        // Drop the pipe before waiting, including on an over-limit stream.
        let read = child
            .stdout
            .take()
            .unwrap()
            .take(count as u64)
            .read_to_end(&mut bytes);
        match io(child.wait())?.code() {
            Some(0) => (),
            Some(4) => return Err(BAD), // rclone file not found
            _ => return Err(OFFLINE),
        }
        io(read)?;
        bytes
    } else {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(anchored(directory).join(name))
            .map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => BAD,
                _ => OFFLINE,
            })?;
        io(file.metadata())?.is_file().then_some(()).ok_or(BAD)?;
        let mut bytes = Vec::new();
        io(file.take(count as u64).read_to_end(&mut bytes))?;
        bytes
    };
    (bytes.len() <= limit).then_some(bytes).ok_or(BAD)
}

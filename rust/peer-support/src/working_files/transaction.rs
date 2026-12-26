//! Writer-only provisioning and compare-and-publish operations under the stable edit lock.
use super::immutable::{
    ArtifactLimits, ImmutableArtifact, ImmutableTarget, InstallBoundary, InstallError, ReadError,
    Scratch, artifact_sha256,
};
use super::*;
use ring::rand::{SecureRandom, SystemRandom};
use rustix::fs::{AtFlags, Dir, RenameFlags};
use std::{io::Write, sync::atomic::Ordering};
use uuid::{Builder, Uuid};

mod voices;
pub use voices::{STAGED_VOICE_MODEL, VOICE_DIRECTORY, VOICE_MODEL, VoiceDraft, VoiceUpload};

/// Allocate a fresh version-4 identity for a newly created resource.
pub fn new_identity() -> Result<Uuid, CaptureError> {
    let mut bytes = [0; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| CaptureError::Io)?;
    Ok(Builder::from_random_bytes(bytes).into_uuid())
}

const DIRECTORY: Mode = Mode::RWXU;
const FILE: Mode = Mode::RUSR.union(Mode::WUSR);

/// Open an ordinary descriptor for syncing or enumerating a pinned directory.
pub(super) fn readable(dir: &File) -> Result<File, CaptureError> {
    fs::openat(
        dir,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(open_error)
}

fn sync_directory(dir: &File) -> Result<(), CaptureError> {
    readable(dir)?.sync_all().map_err(|_| CaptureError::Io)
}

/// Synchronize newly created directories, including their link in the parent.
/// Rechecking existing parents also makes retries after uncertain mkdir durable.
fn ensure_dir(parent: &File, name: &Path, uid: u32) -> Result<File, CaptureError> {
    match fs::mkdirat(parent, name, DIRECTORY) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(err) => return Err(open_error(err)),
    }
    let child = protected_directory(parent, name, uid)?;
    sync_directory(&child)?;
    sync_directory(parent)?;
    Ok(child)
}

const NAMESPACES: [&str; 5] = ["objects", "manifests", "journals", "private", WORKING];

/// Distinguish a known directory conflict from another filesystem failure.
fn directory_mutation_error(error: Errno, conflict: Errno) -> InstallError {
    if error == conflict {
        InstallError::Conflict
    } else {
        open_error(error).into()
    }
}

fn marker(id: Uuid) -> String {
    format!(".bootstrap-{id}")
}

impl WorkingFiles {
    /// Fence further publications when an owner could not acquire its bookkeeping guard after adoption.
    /// Only an authoritative guarded activation update can clear this condition.
    pub fn mark_bookkeeping_fault(&self) {
        self.bookkeeping_fault.store(true, Ordering::Release);
    }

    /// Initialize an empty store or explicitly resume its matching, unfinished UUID.
    /// The returned handle retains the writer lease throughout initial selector publication.
    pub fn provision(path: &Path, id: Uuid) -> Result<Self, CaptureError> {
        Self::provision_with(path, id, || Ok(()))
    }
    fn provision_with(
        path: &Path,
        id: Uuid,
        mut durable_component: impl FnMut() -> Result<(), CaptureError>,
    ) -> Result<Self, CaptureError> {
        let mut store = Self::open(path)?;
        let lease = store.try_writer_lease()?;
        let root = &lease.root;
        let marker = marker(id);
        let mut marked = false;
        let mut empty = true;
        for entry in Dir::read_from(root).map_err(open_error)? {
            let entry = entry.map_err(open_error)?;
            let name = entry
                .file_name()
                .to_str()
                .map_err(|_| CaptureError::UnsafeFile)?;
            if matches!(name, "." | "..") {
                continue;
            }
            empty = false;
            let path = Path::new(name);
            if name == marker {
                let dir = protected_directory(root, path, store.uid)?;
                for entry in Dir::read_from(readable(&dir)?).map_err(open_error)? {
                    if !matches!(
                        entry.map_err(open_error)?.file_name().to_bytes(),
                        b"." | b".."
                    ) {
                        return Err(CaptureError::UnsafeFile);
                    }
                }
                marked = true;
            } else if NAMESPACES.contains(&name) {
                protected_directory(root, path, store.uid)?;
            } else if name == EDIT_LOCK
                || name == "maintenance.json"
                || name.strip_prefix(".immutable-").is_some_and(|s| {
                    s.len() == 32
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                })
            {
                file_handle(root, path, store.uid)?;
            } else {
                return Err(CaptureError::UnsafeFile);
            }
        }
        if !marked && !empty {
            return Err(CaptureError::UnsafeFile);
        }
        ensure_dir(root, Path::new(&marker), store.uid)?;
        durable_component()?;
        match fs::openat(
            root,
            EDIT_LOCK,
            OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::RDWR,
            FILE,
        ) {
            Ok(fd) => {
                fs::fchmod(&fd, FILE).map_err(open_error)?;
            }
            Err(Errno::EXIST) => {}
            Err(e) => return Err(open_error(e)),
        }
        let guard = store.try_edit()?;
        guard.lock.sync_all().map_err(|_| CaptureError::Io)?;
        sync_directory(root)?;
        for name in NAMESPACES {
            guard.check_lock()?;
            ensure_dir(root, Path::new(name), store.uid)?;
            durable_component()?;
        }
        drop(guard);
        store.bootstrap = Some((id, lease));
        Ok(store)
    }
}

impl EditGuard<'_> {
    /// Identity granted by explicit provisioning and still backed by its durable marker.
    pub fn bootstrap_identity(&self) -> Result<Option<Uuid>, CaptureError> {
        let Some((id, _)) = &self.store.bootstrap else {
            return Ok(None);
        };
        Ok(self.has_bootstrap_marker(*id)?.then_some(*id))
    }

    /// Check a protected marker selected by an independently trusted store identity.
    pub fn has_bootstrap_marker(&self, id: Uuid) -> Result<bool, CaptureError> {
        self.check_lock()?;
        let present =
            match protected_directory(&self.store.root, Path::new(&marker(id)), self.store.uid) {
                Ok(_) => true,
                Err(CaptureError::Missing) => false,
                Err(error) => return Err(error),
            };
        self.check_lock()?;
        Ok(present)
    }

    fn retire_marker(&self, id: Uuid) -> Result<(), CaptureError> {
        let name = marker(id);
        let path = Path::new(&name);
        match protected_directory(&self.store.root, path, self.store.uid) {
            Ok(dir) => {
                self.check_lock()?;
                recheck_protected_directory(&dir, &self.store.root, path, self.store.uid)?;
                fs::unlinkat(&self.store.root, path, AtFlags::REMOVEDIR).map_err(open_error)?;
                sync_directory(&self.store.root)
            }
            Err(CaptureError::Missing) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Establish durability of the exact visible selector before replay or a clean acknowledgment.
    pub fn confirm_state(
        &self,
        expected: &[u8; 32],
        store: Uuid,
        limit: u64,
        before_root_sync: impl FnOnce() -> Result<(), InstallError>,
    ) -> Result<(), InstallError> {
        self.confirm_root_record(Path::new("state.json"), expected, limit, before_root_sync)?;
        self.retire_marker(store)
            .map_err(|_| InstallError::DurabilityUnknown)
    }

    fn confirm_root_record(
        &self,
        path: &Path,
        expected: &[u8; 32],
        limit: u64,
        before_root_sync: impl FnOnce() -> Result<(), InstallError>,
    ) -> Result<(), InstallError> {
        self.check_lock()?;
        let (file, meta) = file_handle(&self.store.root, path, self.store.uid)?;
        let captured = read_pinned_regular(&file, &meta, limit)?;
        if artifact_sha256(&captured.bytes) != *expected {
            return Err(InstallError::Conflict);
        }
        reopen_regular(&file, &captured.version)?
            .sync_all()
            .map_err(|_| InstallError::DurabilityUnknown)?;
        before_root_sync().map_err(|_| InstallError::DurabilityUnknown)?;
        sync_directory(&self.store.root).map_err(|_| InstallError::DurabilityUnknown)?;
        let (current, _) = file_handle(&self.store.root, path, self.store.uid)?;
        check_version(&current, &captured.version)?;
        self.check_lock().map_err(InstallError::from)
    }

    /// Bookkeeping failure on this open store inhibits subsequent mutations across edit guards.
    pub fn bookkeeping_fault(&self) -> bool {
        self.store.bookkeeping_fault.load(Ordering::Acquire)
    }

    /// Record whether the owner's last durable activation bookkeeping attempt failed.
    pub fn set_bookkeeping_fault(&self, failed: bool) {
        self.store
            .bookkeeping_fault
            .store(failed, Ordering::Release);
    }

    /// Durably prepare one canonical public object shard under the held guard.
    pub fn prepare_object_parent(&self, id: Uuid) -> Result<(), CaptureError> {
        self.prepare_shard("objects", id)
    }

    /// Durably prepare the canonical private shard only for a sealed record from this store.
    pub fn prepare_private_parent(
        &self,
        store: Uuid,
        prepared: &super::immutable::private_records::PreparedPrivateRecord,
    ) -> Result<(), CaptureError> {
        let identity = prepared.identity();
        if identity.scope().store_uuid() != store {
            return Err(CaptureError::UnsafePath);
        }
        self.prepare_shard("private", identity.scope().record_uuid())
    }

    pub(super) fn prepare_shard(&self, name: &str, id: Uuid) -> Result<(), CaptureError> {
        self.check_lock()?;
        let path = Path::new(name);
        let namespace = protected_directory(&self.store.root, path, self.store.uid)?;
        ensure_dir(&namespace, Path::new(&id.to_string()), self.store.uid)?;
        recheck_protected_directory(&namespace, &self.store.root, path, self.store.uid)?;
        self.check_lock()
    }

    /// Install the immutable bounded journal for a typed transaction UUID.
    pub fn install_journal(
        &self,
        id: Uuid,
        bytes: &[u8],
        limits: ArtifactLimits,
    ) -> Result<[u8; 32], InstallError> {
        Ok(*self
            .install_immutable(&ImmutableTarget::journal(id)?, bytes, limits)?
            .sha256())
    }

    /// Read only the journal selected by identity and digest.
    pub fn read_journal(
        &self,
        id: Uuid,
        hash: &[u8; 32],
        limits: ArtifactLimits,
    ) -> Result<Vec<u8>, ReadError> {
        let target = ImmutableTarget::journal(id).map_err(|_| CaptureError::UnsafePath)?;
        Ok(self.read_immutable(&target, hash, limits)?.bytes().to_vec())
    }

    /// Bounded read of a protected current pointer. Only ENOENT means absent.
    pub fn read_state(&self, limit: u64) -> Result<Option<Vec<u8>>, CaptureError> {
        self.read_root_record("state.json", limit)
    }

    fn read_root_record(&self, name: &str, limit: u64) -> Result<Option<Vec<u8>>, CaptureError> {
        self.check_lock()?;
        let bytes = self.read_leaf(&self.store.root, Path::new(name), limit)?;
        self.check_lock()?;
        Ok(bytes)
    }

    fn read_leaf(
        &self,
        parent: &File,
        name: &Path,
        limit: u64,
    ) -> Result<Option<Vec<u8>>, CaptureError> {
        let (handle, metadata) = match file_handle(parent, name, self.store.uid) {
            Err(CaptureError::Missing) => return Ok(None),
            result => result?,
        };
        let data = read_pinned_regular(&handle, &metadata, limit)?;
        let (current, _) = file_handle(parent, name, self.store.uid).map_err(on_recheck)?;
        check_version(&current, &data.version)?;
        Ok(Some(data.bytes))
    }

    /// CAS state.json and synchronize its directory. A rename followed by a
    /// sync or validation error is always reported as durability unknown.
    pub fn replace_state(
        &self,
        expected: Option<&[u8; 32]>,
        bytes: &[u8],
        limit: u64,
    ) -> Result<(), InstallError> {
        self.replace_state_checked(expected, bytes, limit, || Ok(()), || Ok(()))
    }

    /// Stage the new selector before the product's final inventory recheck.
    pub fn replace_state_checked(
        &self,
        expected: Option<&[u8; 32]>,
        bytes: &[u8],
        limit: u64,
        recheck: impl FnOnce() -> Result<(), InstallError>,
        after_rename: impl FnOnce() -> Result<(), InstallError>,
    ) -> Result<(), InstallError> {
        if expected.is_none() && self.bootstrap_identity()?.is_none() {
            return Err(InstallError::Conflict);
        }
        self.replace_root_record(
            Path::new("state.json"),
            expected,
            bytes,
            limit,
            recheck,
            after_rename,
        )?;
        if let Some((id, _)) = &self.store.bootstrap {
            self.retire_marker(*id)
                .map_err(|_| InstallError::DurabilityUnknown)?;
        }
        Ok(())
    }

    /// Read the offline maintenance reservation, if present, on this protected root.
    pub fn read_maintenance(&self, limit: u64) -> Result<Option<Vec<u8>>, CaptureError> {
        self.read_root_record("maintenance.json", limit)
    }

    /// Reserve or finish the exact maintenance request under the stopped writer's lease.
    pub fn replace_maintenance(
        &self,
        lease: &WriterLease,
        expected: Option<&[u8; 32]>,
        bytes: &[u8],
        limit: u64,
        after_rename: impl FnOnce() -> Result<(), InstallError>,
    ) -> Result<(), InstallError> {
        self.check_writer_lease(lease)?;
        self.replace_root_record(
            Path::new("maintenance.json"),
            expected,
            bytes,
            limit,
            || self.check_writer_lease(lease).map_err(InstallError::from),
            after_rename,
        )
    }

    /// Sync and recheck the exact record before relying on a recovered reservation.
    pub fn confirm_maintenance(
        &self,
        expected: &[u8; 32],
        limit: u64,
        before_root_sync: impl FnOnce() -> Result<(), InstallError>,
    ) -> Result<(), InstallError> {
        self.confirm_root_record(
            Path::new("maintenance.json"),
            expected,
            limit,
            before_root_sync,
        )
    }

    /// Read the bounded management operation ledger under the same protected root and edit lock.
    pub fn read_operations(&self, limit: u64) -> Result<Option<Vec<u8>>, CaptureError> {
        self.read_root_record("operations.json", limit)
    }

    /// Publish frozen execution intent or observed outcomes using guarded root-record CAS.
    pub fn replace_operations(
        &self,
        expected: Option<&[u8; 32]>,
        bytes: &[u8],
        limit: u64,
    ) -> Result<(), InstallError> {
        self.replace_operations_checked(expected, bytes, limit, || Ok(()))
    }

    /// Publish an operation record with a checkpoint between rename and directory sync.
    pub fn replace_operations_checked(
        &self,
        expected: Option<&[u8; 32]>,
        bytes: &[u8],
        limit: u64,
        after_rename: impl FnOnce() -> Result<(), InstallError>,
    ) -> Result<(), InstallError> {
        self.replace_root_record(
            Path::new("operations.json"),
            expected,
            bytes,
            limit,
            || Ok(()),
            after_rename,
        )
    }

    /// Read the manually selected permanent links under the protected store edit guard.
    pub fn read_permanent_links(&self, limit: u64) -> Result<Option<Vec<u8>>, CaptureError> {
        self.read_root_record("permanent-links.json", limit)
    }

    /// Replace exactly the observed link-state record under the active writer lifetime.
    pub fn replace_permanent_links(
        &self,
        lease: &WriterLease,
        expected: Option<&[u8; 32]>,
        bytes: &[u8],
        limit: u64,
    ) -> Result<(), InstallError> {
        self.replace_root_record(
            Path::new("permanent-links.json"),
            expected,
            bytes,
            limit,
            || self.check_writer_lease(lease).map_err(InstallError::from),
            || Ok(()),
        )
    }

    /// Read the API key digests under the store edit guard. No recoverable secret is stored.
    pub fn read_access_keys(&self, limit: u64) -> Result<Option<Vec<u8>>, CaptureError> {
        self.read_root_record("access-keys.json", limit)
    }

    /// Compare-and-swap the complete API key roster and synchronize the store directory.
    pub fn replace_access_keys(
        &self,
        expected: Option<&[u8; 32]>,
        bytes: &[u8],
        limit: u64,
    ) -> Result<(), InstallError> {
        self.replace_root_record(
            Path::new("access-keys.json"),
            expected,
            bytes,
            limit,
            || Ok(()),
            || Ok(()),
        )
    }

    fn replace_root_record(
        &self,
        name: &Path,
        expected: Option<&[u8; 32]>,
        bytes: &[u8],
        limit: u64,
        recheck: impl FnOnce() -> Result<(), InstallError>,
        after_rename: impl FnOnce() -> Result<(), InstallError>,
    ) -> Result<(), InstallError> {
        if bytes.len() as u64 > limit {
            return Err(InstallError::Limits);
        }
        let root = readable(&self.store.root)?;
        let mut stage = stage(&root, bytes)?;
        recheck()?;
        stage.check_name()?;
        self.check_lock()?;
        let current = self.read_leaf(&root, name, limit)?;
        self.check_lock()?;
        if current.as_deref().map(artifact_sha256).as_ref() != expected {
            return Err(InstallError::Conflict);
        }
        publish(&mut stage, &root, name, expected.is_none())?;
        after_rename().map_err(|_| InstallError::DurabilityUnknown)?;
        root.sync_all()
            .map_err(|_| InstallError::DurabilityUnknown)?;
        self.check_lock()
            .map_err(|_| InstallError::DurabilityUnknown)?;
        let current = self
            .read_leaf(&root, name, limit)
            .map_err(|_| InstallError::DurabilityUnknown)?;
        self.check_lock()
            .map_err(|_| InstallError::DurabilityUnknown)?;
        if current.as_deref() != Some(bytes) {
            return Err(InstallError::DurabilityUnknown);
        }
        Ok(())
    }

    /// Resolve only validated canonical path components; readers never mkdir.
    fn working_parent(&self, path: &CapturePath, create: bool) -> Result<File, CaptureError> {
        let mut parent = self.store.open_working()?;
        for component in path
            .relative()
            .parent()
            .ok_or(CaptureError::UnsafePath)?
            .components()
        {
            let name = Path::new(component.as_os_str());
            parent = if create {
                ensure_dir(&parent, name, self.store.uid)?
            } else {
                protected_directory(&parent, name, self.store.uid)?
            };
        }
        Ok(parent)
    }

    /// Retry one recorded, empty retired port directory. Never remove its contents.
    pub fn prune_directory(&self, current: &CapturePath) -> Result<(), InstallError> {
        self.check_lock()?;
        let parent = match self.working_parent(current, false) {
            Ok(dir) => dir,
            Err(CaptureError::Missing) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let name = current
            .relative()
            .file_name()
            .ok_or(InstallError::InvalidTarget)?
            .as_ref();
        match protected_directory(&parent, name, self.store.uid) {
            Ok(opened) => {
                check_inode(&parent, &self.working_parent(current, false)?)?;
                recheck_protected_directory(&opened, &parent, name, self.store.uid)?;
                self.check_lock()?;
                fs::unlinkat(&parent, name, AtFlags::REMOVEDIR)
                    .map_err(|error| directory_mutation_error(error, Errno::NOTEMPTY))?;
            }
            Err(CaptureError::Missing) => {}
            Err(e) => return Err(e.into()),
        }
        sync_directory(&parent).map_err(|_| InstallError::DurabilityUnknown)
    }

    /// Publish verified immutable bytes or a removal only over their recorded
    /// source. Already-target retries sync the parent again.
    pub fn reconcile_file(
        &self,
        path: &CapturePath,
        source: Option<&[u8; 32]>,
        target: Option<&ImmutableArtifact>,
        limit: u64,
    ) -> Result<(), InstallError> {
        self.reconcile_file_with(path, source, target, limit, |_| {})
    }

    fn reconcile_file_with(
        &self,
        path: &CapturePath,
        source: Option<&[u8; 32]>,
        target: Option<&ImmutableArtifact>,
        limit: u64,
        mut boundary: impl FnMut(InstallBoundary),
    ) -> Result<(), InstallError> {
        self.check_lock()?;
        if target.is_some_and(|t| !t.public_object) {
            return Err(InstallError::InvalidTarget);
        }
        let parent = match self.working_parent(path, target.is_some()) {
            Err(CaptureError::Missing) if target.is_none() => return Ok(()),
            result => result?,
        };
        let leaf = path
            .relative()
            .file_name()
            .ok_or(InstallError::InvalidTarget)?
            .as_ref();
        let root = readable(&self.store.root)?;
        let current_hash = || -> Result<Option<[u8; 32]>, CaptureError> {
            let current = self.read_leaf(&parent, leaf, limit)?;
            check_inode(&parent, &self.working_parent(path, false)?)?;
            self.check_lock()?;
            Ok(current.as_deref().map(artifact_sha256))
        };
        let target_hash = target.map(|artifact| artifact.sha256());
        let current = current_hash()?;
        if current.as_ref() != target_hash {
            if current.as_ref() != source {
                return Err(InstallError::Conflict);
            }
            // Stage outside working/ so a crash never imports a temp file.
            let mut scratch = target
                .map(|artifact| stage(&root, artifact.bytes()))
                .transpose()?;
            boundary(InstallBoundary::BeforePublish);
            if current_hash()?.as_ref() != source {
                return Err(InstallError::Conflict);
            }
            if let Some(scratch) = &mut scratch {
                scratch.check_name()?;
                publish(scratch, &parent, leaf, source.is_none())?;
            } else {
                fs::unlinkat(&parent, leaf, AtFlags::empty()).map_err(|_| InstallError::Io)?;
            }
        } else if target.is_some() {
            let (handle, metadata) = file_handle(&parent, leaf, self.store.uid)?;
            let version = FileVersion::from(&metadata);
            reopen_regular(&handle, &version)?
                .sync_all()
                .map_err(|_| InstallError::DurabilityUnknown)?;
            check_version(&handle, &version).map_err(|_| InstallError::DurabilityUnknown)?;
        }
        boundary(InstallBoundary::BeforeParentSync);
        sync_directory(&parent).map_err(|_| InstallError::DurabilityUnknown)?;
        if current_hash()
            .map_err(|_| InstallError::DurabilityUnknown)?
            .as_ref()
            != target_hash
        {
            return Err(InstallError::DurabilityUnknown);
        }
        Ok(())
    }
}

fn stage<'a>(parent: &'a File, bytes: &[u8]) -> Result<Scratch<'a>, InstallError> {
    let mut scratch = Scratch::create(parent)?;
    scratch
        .file
        .write_all(bytes)
        .map_err(|_| InstallError::Io)?;
    scratch.file.sync_all().map_err(|_| InstallError::Io)?;
    Ok(scratch)
}

fn publish(
    scratch: &mut Scratch<'_>,
    parent: &File,
    leaf: &Path,
    missing: bool,
) -> Result<(), InstallError> {
    let flags = if missing {
        RenameFlags::NOREPLACE
    } else {
        RenameFlags::empty()
    };
    if !scratch.try_publish(parent, leaf, flags)? {
        return Err(InstallError::Conflict);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fixture, directory, write};
    use super::*;

    #[test]
    fn access_key_roster_requires_a_bounded_compare_and_swap() {
        let fixture = Fixture::new();
        let store = fixture.open();
        let guard = store.try_edit().unwrap();
        let first = b"first roster";
        let updated = b"updated roster";
        assert_eq!(guard.read_access_keys(64), Ok(None));
        assert_eq!(
            guard.replace_access_keys(None, first, 1),
            Err(InstallError::Limits)
        );
        assert_eq!(guard.read_access_keys(64), Ok(None));
        guard.replace_access_keys(None, first, 64).unwrap();
        assert_eq!(guard.read_access_keys(1), Err(CaptureError::Limits));
        assert_eq!(
            guard.replace_access_keys(None, updated, 64),
            Err(InstallError::Conflict)
        );
        assert_eq!(guard.read_access_keys(64), Ok(Some(first.to_vec())));
        guard
            .replace_access_keys(Some(&artifact_sha256(first)), updated, 64)
            .unwrap();
        drop(guard);
        assert_eq!(
            fixture.open().try_edit().unwrap().read_access_keys(64),
            Ok(Some(updated.to_vec()))
        );
    }

    #[test]
    fn operation_ledger_reports_an_unexpected_post_publish_record() {
        let fixture = Fixture::new();
        let store = fixture.open();
        let guard = store.try_edit().unwrap();
        let intended = b"prepared operation";
        let unexpected = b"external operation";
        assert_eq!(
            guard.replace_operations_checked(None, intended, 64, || {
                assert_eq!(guard.read_operations(64), Ok(Some(intended.to_vec())));
                write(&fixture.root.join("operations.json"), unexpected);
                Ok(())
            }),
            Err(InstallError::DurabilityUnknown)
        );
        assert_eq!(guard.read_operations(64), Ok(Some(unexpected.to_vec())));
        guard
            .replace_operations(Some(&artifact_sha256(unexpected)), intended, 64)
            .unwrap();
        assert_eq!(guard.read_operations(64), Ok(Some(intended.to_vec())));
    }

    #[test]
    fn retired_working_directory_is_pruned_only_when_empty() {
        let fixture = Fixture::new();
        let store = fixture.open();
        let guard = store.try_edit().unwrap();
        let retired = CapturePath::new("ports/retired", FileRequirement::Required).unwrap();
        let parent = fixture.root.join("working/ports");
        guard.prune_directory(&retired).unwrap();
        assert!(!parent.exists());

        write(&parent, b"operator contents");
        assert_eq!(
            guard.prune_directory(&retired),
            Err(InstallError::Store(CaptureError::UnsafeFile))
        );
        assert_eq!(std::fs::read(&parent).unwrap(), b"operator contents");
        std::fs::remove_file(&parent).unwrap();

        let leaf = parent.join("retired");
        directory(&parent);
        directory(&leaf);
        let untracked = leaf.join("untracked.json");
        write(&untracked, b"operator contents");
        assert_eq!(guard.prune_directory(&retired), Err(InstallError::Conflict));
        assert_eq!(std::fs::read(&untracked).unwrap(), b"operator contents");
        std::fs::remove_file(&untracked).unwrap();
        guard.prune_directory(&retired).unwrap();
        guard.prune_directory(&retired).unwrap();
        assert!(!leaf.exists());
        write(&leaf, b"unexpected file");
        assert_eq!(
            guard.prune_directory(&retired),
            Err(InstallError::Store(CaptureError::UnsafeFile))
        );
        assert_eq!(std::fs::read(leaf).unwrap(), b"unexpected file");
    }

    #[test]
    fn working_file_reconciliation_never_materializes_a_journal_or_missing_parent() {
        let fixture = Fixture::new();
        directory(&fixture.root.join("journals"));
        let store = fixture.open();
        let guard = store.try_edit().unwrap();
        let target = ImmutableTarget::journal(Uuid::nil()).unwrap();
        let limits = ArtifactLimits {
            max_path_bytes: 128,
            max_file_bytes: 64,
        };
        let installed = guard.install_immutable(&target, b"{}", limits).unwrap();
        let journal = guard
            .read_immutable(&target, installed.sha256(), limits)
            .unwrap();
        let path =
            CapturePath::new("ports/retired/settings.json", FileRequirement::Required).unwrap();
        assert_eq!(
            guard.reconcile_file(&path, None, Some(&journal), 64),
            Err(InstallError::InvalidTarget)
        );
        assert_eq!(guard.reconcile_file(&path, None, None, 64), Ok(()));
        assert!(!fixture.root.join("working/ports").exists());
    }

    #[test]
    fn working_file_recovery_preserves_operator_edits_and_retries_its_selection() {
        let fixture = Fixture::new();
        directory(&fixture.root.join("objects"));
        let port = fixture.root.join("working/ports");
        directory(&port);
        let port = port.join("radio");
        directory(&port);
        let path =
            CapturePath::new("ports/radio/metadata.json", FileRequirement::Optional).unwrap();
        let file = port.join("metadata.json");
        let previous = br#"{"name":"Previous station"}"#;
        let selected = br#"{"name":"Selected station"}"#;
        let external = br#"{"name":"Offline operator edit"}"#;
        let source = artifact_sha256(previous);
        let limit = 128;
        let artifact = {
            let store = fixture.open();
            let guard = store.try_edit().unwrap();
            let id = new_identity().unwrap();
            let target = ImmutableTarget::public_object(&id.to_string(), "selected").unwrap();
            let limits = ArtifactLimits {
                max_path_bytes: 128,
                max_file_bytes: limit,
            };
            guard.prepare_object_parent(id).unwrap();
            let installed = guard.install_immutable(&target, selected, limits).unwrap();
            let artifact = guard
                .read_immutable(&target, installed.sha256(), limits)
                .unwrap();

            write(&file, external);
            assert_eq!(
                guard.reconcile_file(&path, Some(&source), Some(&artifact), limit),
                Err(InstallError::Conflict)
            );
            assert_eq!(std::fs::read(&file).unwrap(), external);

            for (when, before_edit, expected) in [
                (
                    InstallBoundary::BeforePublish,
                    previous.as_slice(),
                    InstallError::Conflict,
                ),
                (
                    InstallBoundary::BeforeParentSync,
                    selected.as_slice(),
                    InstallError::DurabilityUnknown,
                ),
            ] {
                write(&file, previous);
                let result = guard.reconcile_file_with(
                    &path,
                    Some(&source),
                    Some(&artifact),
                    limit,
                    |boundary| {
                        if boundary == when {
                            assert_eq!(std::fs::read(&file).unwrap(), before_edit);
                            write(&file, external);
                        }
                    },
                );
                assert_eq!(result, Err(expected));
                assert_eq!(std::fs::read(&file).unwrap(), external);
            }

            write(&file, previous);
            guard
                .reconcile_file(&path, Some(&source), Some(&artifact), limit)
                .unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), selected);
            artifact
        };

        let store = fixture.open();
        let guard = store.try_edit().unwrap();
        guard
            .reconcile_file(&path, Some(&source), Some(&artifact), limit)
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), selected);
        for _ in 0..2 {
            guard
                .reconcile_file(&path, Some(artifact.sha256()), None, limit)
                .unwrap();
            assert!(!file.exists());
        }

        let working = fixture.root.join(WORKING);
        let offline = fixture.root.join("working-saved");
        std::fs::rename(&working, &offline).unwrap();
        assert_eq!(
            guard.reconcile_file(&path, None, Some(&artifact), limit),
            Err(InstallError::Store(CaptureError::Missing))
        );
        assert!(!working.exists());
        std::fs::rename(offline, working).unwrap();
        guard
            .reconcile_file(&path, None, Some(&artifact), limit)
            .unwrap();
        assert_eq!(std::fs::read(file).unwrap(), selected);
    }

    #[test]
    fn exclusive_publish_preserves_a_concurrent_record_and_retires_its_stage() {
        let fixture = Fixture::new();
        let store = fixture.open();
        let root = readable(&store.root).unwrap();
        let leaf = Path::new("operations.json");
        let mut scratch = stage(&root, b"staged record").unwrap();
        let name = fixture.root.join(scratch.name.as_str());
        write(&fixture.root.join(leaf), b"independently published record");
        assert_eq!(
            publish(&mut scratch, &root, leaf, true),
            Err(InstallError::Conflict)
        );
        drop(scratch);
        assert!(!name.exists());
        assert_eq!(
            std::fs::read(fixture.root.join(leaf)).unwrap(),
            b"independently published record"
        );

        let mut scratch = stage(&root, b"replacement").unwrap();
        let name = fixture.root.join(scratch.name.as_str());
        let leaf = Path::new("config.json");
        let occupied = fixture.root.join(leaf);
        // The replacement target became a directory after the stage was ready.
        directory(&occupied);
        write(&occupied.join("note"), b"operator notes");
        assert_eq!(
            publish(&mut scratch, &root, leaf, false),
            Err(InstallError::Io)
        );
        drop(scratch);
        assert!(!name.exists());
        assert_eq!(
            std::fs::read(occupied.join("note")).unwrap(),
            b"operator notes"
        );
    }

    #[test]
    fn interrupted_layout_requires_the_original_marker_and_service_owned_parents() {
        for stop in [1, 3] {
            let f = Fixture::new();
            let path = f.root.join("bootstrap-test");
            directory(&path);
            let id = new_identity().unwrap();
            let mut n = 0;
            assert!(
                WorkingFiles::provision_with(&path, id, || {
                    n += 1;
                    if n == stop {
                        Err(CaptureError::Io)
                    } else {
                        Ok(())
                    }
                })
                .is_err()
            );
            assert!(WorkingFiles::provision(&path, new_identity().unwrap()).is_err());

            let note = path.join(marker(id)).join("note");
            write(&note, b"operator notes");
            assert!(matches!(
                WorkingFiles::provision(&path, id),
                Err(CaptureError::UnsafeFile)
            ));
            assert_eq!(std::fs::read(&note).unwrap(), b"operator notes");
            std::fs::remove_file(note).unwrap();

            let resumed = WorkingFiles::provision(&path, id).unwrap();
            let guard = resumed.try_edit().unwrap();
            assert_eq!(guard.bootstrap_identity().unwrap(), Some(id));
            guard.replace_state(None, b"selected", 64).unwrap();
            assert_eq!(guard.bootstrap_identity().unwrap(), None);
            std::fs::remove_file(path.join("state.json")).unwrap();
            drop(guard);
            drop(resumed);
            assert!(WorkingFiles::provision(&path, id).is_err());
        }
    }

    #[test]
    fn first_selector_recovery_accepts_canonical_staging_residue() {
        let fixture = Fixture::new();
        let path = fixture.root.join("initial-selector");
        directory(&path);
        let id = new_identity().unwrap();
        let interrupted = WorkingFiles::provision(&path, id).unwrap();
        let editing = interrupted.try_edit().unwrap();
        let residue = path.join(".immutable-0123456789abcdef0123456789abcdef");
        write(&residue, b"abandoned selector bytes");
        drop(editing);
        drop(interrupted);

        for name in [
            ".immutable-maintenance-notes.txt",
            ".immutable-0123456789abcdef0123456789abcdeF",
        ] {
            let note = path.join(name);
            write(&note, b"operator notes");
            assert!(matches!(
                WorkingFiles::provision(&path, id),
                Err(CaptureError::UnsafeFile)
            ));
            assert_eq!(std::fs::read(&note).unwrap(), b"operator notes");
            assert_eq!(
                std::fs::read(&residue).unwrap(),
                b"abandoned selector bytes"
            );
            std::fs::remove_file(note).unwrap();
        }

        let resumed = WorkingFiles::provision(&path, id).unwrap();
        let guard = resumed.try_edit().unwrap();
        assert_eq!(guard.bootstrap_identity().unwrap(), Some(id));
        assert_eq!(guard.read_state(64).unwrap(), None);
        guard.replace_state(None, b"selected", 64).unwrap();
        assert_eq!(guard.bootstrap_identity().unwrap(), None);
        drop(guard);
        drop(resumed);

        let reopened = WorkingFiles::open(&path).unwrap();
        assert_eq!(
            reopened.try_edit().unwrap().read_state(64).unwrap(),
            Some(b"selected".to_vec())
        );
        assert_eq!(std::fs::read(residue).unwrap(), b"abandoned selector bytes");
    }

    #[test]
    fn provisioning_does_not_write_into_retired_directories_and_retries_cleanly() {
        let fixture = Fixture::new();
        let path = fixture.root.join("initial");
        directory(&path);
        let retired = WorkingFiles::open(&path).unwrap();
        std::fs::remove_dir(&path).unwrap();
        assert_eq!(
            ensure_dir(&retired.root, Path::new("working"), retired.uid).unwrap_err(),
            CaptureError::Missing
        );
        for (result, conflict) in [
            (
                fs::mkdirat(&retired.root, "working", DIRECTORY),
                Errno::EXIST,
            ),
            (
                fs::unlinkat(&retired.root, "working", AtFlags::REMOVEDIR),
                Errno::NOTEMPTY,
            ),
        ] {
            assert_eq!(
                directory_mutation_error(result.unwrap_err(), conflict),
                InstallError::Store(CaptureError::Missing)
            );
        }

        directory(&path);
        let id = Uuid::nil();
        let interrupted = WorkingFiles::provision_with(&path, id, || {
            std::fs::remove_dir(path.join(marker(id))).unwrap();
            std::fs::remove_dir(&path).unwrap();
            Ok(())
        });
        assert_eq!(interrupted.unwrap_err(), CaptureError::Missing);
        assert!(!path.exists());

        directory(&path);
        let retried = WorkingFiles::provision(&path, id).unwrap();
        assert_eq!(
            retried.try_edit().unwrap().bootstrap_identity(),
            Ok(Some(id))
        );
    }

    #[test]
    fn provisioning_retains_the_anchored_directory_lease_through_first_selector() {
        let fixture = Fixture::new();
        let path = fixture.root.join("leased");
        directory(&path);
        let observer = WorkingFiles::open(&path).unwrap();
        let contender = readable(&observer.root).unwrap();
        let contend = || fs::flock(&contender, FlockOperation::NonBlockingLockExclusive);
        let configured = WorkingFiles::provision_with(&path, new_identity().unwrap(), || {
            assert_eq!(contend(), Err(Errno::WOULDBLOCK));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            contend(),
            Err(Errno::WOULDBLOCK),
            "provisioning released the writer before the first selector"
        );
        {
            let guard = configured.try_edit().unwrap();
            guard.replace_state(None, b"selected", 64).unwrap();
            assert_eq!(contend(), Err(Errno::WOULDBLOCK));
        }
        assert_eq!(contend(), Err(Errno::WOULDBLOCK));
        drop(configured);
        assert!(contend().is_ok());
    }

    #[test]
    fn rename_before_failed_sync_is_read_back_as_possibly_committed() {
        let fixture = Fixture::new();
        let path = fixture.root.join("initial");
        directory(&path);
        let id = Uuid::nil();
        let store = WorkingFiles::provision(&path, id).unwrap();
        let guard = store.try_edit().unwrap();
        assert_eq!(
            guard.replace_state_checked(None, b"selected", 64, || Ok(()), || Err(InstallError::Io)),
            Err(InstallError::DurabilityUnknown)
        );
        assert_eq!(guard.read_state(64).unwrap().unwrap(), b"selected");
        assert_eq!(
            guard.replace_state(None, b"other", 64),
            Err(InstallError::Conflict)
        );
        drop(guard);
        drop(store);

        let reopened = WorkingFiles::open(&path).unwrap();
        let guard = reopened.try_edit().unwrap();
        assert!(guard.bootstrap_identity().unwrap().is_none());
        assert!(guard.has_bootstrap_marker(id).unwrap());
        assert_eq!(
            guard.confirm_state(&artifact_sha256(b"other"), id, 64, || {
                panic!("a different selector must not be confirmed")
            }),
            Err(InstallError::Conflict)
        );
        assert!(guard.has_bootstrap_marker(id).unwrap());
        assert_eq!(guard.read_state(64).unwrap().unwrap(), b"selected");

        let expected = artifact_sha256(b"selected");
        let marker_path = path.join(marker(id));
        super::super::tests::mode(&marker_path, 0o750);
        assert_eq!(
            guard.has_bootstrap_marker(id),
            Err(CaptureError::UnsafeFile)
        );
        assert_eq!(
            guard.confirm_state(&expected, id, 64, || Ok(())),
            Err(InstallError::DurabilityUnknown)
        );
        assert_eq!(guard.read_state(64).unwrap().unwrap(), b"selected");
        assert!(marker_path.is_dir());

        super::super::tests::mode(&marker_path, 0o700);
        guard.confirm_state(&expected, id, 64, || Ok(())).unwrap();
        assert!(!guard.has_bootstrap_marker(id).unwrap());
        guard
            .replace_state(Some(&expected), b"selected", 64)
            .unwrap();
    }
}

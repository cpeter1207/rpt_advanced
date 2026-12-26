//! Protected on-disk staging for one Piper model and its companion configuration.
use super::*;

/// Protected child namespace under the controller configuration root.
pub const VOICE_DIRECTORY: &str = "speech-voices";
/// Final filename passed to the speech provider.
pub const VOICE_MODEL: &str = "voice.onnx";
/// Draft filename used for off-line provider validation before publication.
pub const STAGED_VOICE_MODEL: &str = "voice.part.onnx";
const PART_CONFIG: &str = "voice.part.onnx.json";
const CONFIG: &str = "voice.onnx.json";
const METADATA: &str = "upload.json";

/// The bounded metadata and current committed prefix of a voice upload.
#[derive(Debug)]
pub struct VoiceUpload {
    pub id: Uuid,
    pub metadata: Vec<u8>,
    pub offset: u64,
    pub ready: bool,
}

struct DraftLeaf {
    file: File,
    version: FileVersion,
}

impl DraftLeaf {
    fn open(dir: &File, name: &str, uid: u32) -> Result<Self, CaptureError> {
        let (handle, metadata) = file_handle(dir, Path::new(name), uid)?;
        let version = FileVersion::from(&metadata);
        let file = reopen_regular(&handle, &version)?;
        Ok(Self { file, version })
    }
}

/// A complete upload pinned across an off-lock speech probe. Keep the directory
/// and all three files open so their inodes cannot be recycled during the probe.
pub struct VoiceDraft {
    store: File,
    id: Uuid,
    dir: File,
    model: DraftLeaf,
    config: DraftLeaf,
    metadata: DraftLeaf,
}

impl VoiceDraft {
    /// Read-only model descriptor for the speech provider.
    pub fn model(&self) -> &File {
        &self.model.file
    }

    /// Read-only companion descriptor shared by the staged and final names.
    pub fn config(&self) -> &File {
        &self.config.file
    }
}

fn write_leaf(dir: &File, leaf: &str, bytes: &[u8]) -> Result<(), InstallError> {
    let mut scratch = stage(dir, bytes)?;
    publish(&mut scratch, dir, Path::new(leaf), true)
}

impl EditGuard<'_> {
    fn voice_root(&self) -> Result<File, CaptureError> {
        protected_directory(&self.store.root, Path::new(VOICE_DIRECTORY), self.store.uid)
    }

    fn voice_dir(&self, root: &File, id: Uuid) -> Result<File, CaptureError> {
        protected_directory(root, Path::new(&id.to_string()), self.store.uid)
    }

    pub fn voice_upload(&self, id: Uuid, limit: u64) -> Result<Option<VoiceUpload>, CaptureError> {
        self.check_lock()?;
        let dir = match self.voice_root().and_then(|root| self.voice_dir(&root, id)) {
            Ok(dir) => dir,
            Err(CaptureError::Missing) => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(metadata) = self.read_leaf(&dir, Path::new(METADATA), limit)? else {
            return Ok(None);
        };
        file_handle(&dir, Path::new(CONFIG), self.store.uid)?;
        let (ready, offset) = match file_handle(&dir, Path::new(VOICE_MODEL), self.store.uid) {
            Ok((_, file)) => (true, file.len()),
            Err(CaptureError::Missing) => (
                false,
                file_handle(&dir, Path::new(STAGED_VOICE_MODEL), self.store.uid)?
                    .1
                    .len(),
            ),
            Err(error) => return Err(error),
        };
        self.check_lock()?;
        Ok(Some(VoiceUpload {
            id,
            metadata,
            offset,
            ready,
        }))
    }

    pub fn voice_uploads(&self, limit: u64) -> Result<Vec<VoiceUpload>, CaptureError> {
        self.check_lock()?;
        let root = match self.voice_root() {
            Ok(root) => root,
            Err(CaptureError::Missing) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut uploads = Vec::new();
        for entry in Dir::read_from(readable(&root)?).map_err(open_error)? {
            let entry = entry.map_err(open_error)?;
            let Some(id) = entry
                .file_name()
                .to_str()
                .ok()
                .and_then(|key| Uuid::parse_str(key).ok().filter(|id| id.to_string() == key))
            else {
                continue;
            };
            if let Some(upload) = self.voice_upload(id, limit)? {
                uploads.push(upload);
            }
        }
        uploads.sort_unstable_by_key(|voice| voice.id);
        Ok(uploads)
    }

    /// Publish the metadata last so an interrupted initialization cannot appear as a draft.
    pub fn create_voice(
        &self,
        lease: &WriterLease,
        id: Uuid,
        metadata: &[u8],
        config: &[u8],
    ) -> Result<(), InstallError> {
        self.check_writer_lease(lease)?;
        let root = ensure_dir(&self.store.root, Path::new(VOICE_DIRECTORY), self.store.uid)?;
        fs::mkdirat(&root, id.to_string().as_str(), DIRECTORY)
            .map_err(|error| directory_mutation_error(error, Errno::EXIST))?;
        let dir = self.voice_dir(&root, id)?;
        write_leaf(&dir, STAGED_VOICE_MODEL, &[])?;
        write_leaf(&dir, CONFIG, config)?;
        fs::linkat(&dir, CONFIG, &dir, PART_CONFIG, AtFlags::empty()).map_err(open_error)?;
        write_leaf(&dir, METADATA, metadata)?;
        sync_directory(&dir)
            .and_then(|()| sync_directory(&root))
            .map_err(|_| InstallError::DurabilityUnknown)
    }

    /// Synchronize only at the observed offset. Report when the complete draft can be tested.
    /// An empty chunk at the final offset can retry an interrupted validation.
    pub fn append_voice(
        &self,
        lease: &WriterLease,
        id: Uuid,
        offset: u64,
        size: u64,
        chunk: &[u8],
    ) -> Result<bool, InstallError> {
        self.append_voice_with(lease, id, offset, size, chunk, || {})
    }

    pub(in crate::working_files) fn append_voice_with(
        &self,
        lease: &WriterLease,
        id: Uuid,
        offset: u64,
        size: u64,
        chunk: &[u8],
        before_rollback: impl FnOnce(),
    ) -> Result<bool, InstallError> {
        self.check_writer_lease(lease)?;
        let next = offset
            .checked_add(chunk.len() as u64)
            .filter(|next| *next <= size)
            .ok_or(InstallError::Limits)?;
        if size == 0 || chunk.is_empty() && next != size {
            return Err(InstallError::Conflict);
        }
        let dir = self.voice_dir(&self.voice_root()?, id)?;
        file_handle(&dir, Path::new(METADATA), self.store.uid)?;
        file_handle(&dir, Path::new(CONFIG), self.store.uid)?;
        let (before, metadata) = file_handle(&dir, Path::new(STAGED_VOICE_MODEL), self.store.uid)?;
        if metadata.len() != offset {
            return Err(InstallError::Conflict);
        }
        let mut file = File::from(
            fs::openat(
                &dir,
                STAGED_VOICE_MODEL,
                OFlags::WRONLY | OFlags::APPEND | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(open_error)?,
        );
        check_inode(&before, &file)?;
        if file
            .write_all(chunk)
            .and_then(|()| file.sync_all())
            .is_err()
        {
            before_rollback();
            if file.set_len(offset).and_then(|()| file.sync_all()).is_err() {
                return Err(InstallError::DurabilityUnknown);
            }
            return Err(InstallError::Io);
        }
        Ok(next == size)
    }

    /// Pin the complete model, companion, and upload metadata before unlocking.
    pub fn open_voice_draft(
        &self,
        lease: &WriterLease,
        id: Uuid,
        size: u64,
    ) -> Result<VoiceDraft, InstallError> {
        self.check_writer_lease(lease)?;
        let uid = self.store.uid;
        let dir = self.voice_dir(&self.voice_root()?, id)?;
        let model = DraftLeaf::open(&dir, STAGED_VOICE_MODEL, uid)?;
        if size == 0 || model.version.size != size {
            return Err(InstallError::Conflict);
        }
        let draft = VoiceDraft {
            store: directory_handle(&self.store.root, Path::new("."))?,
            id,
            model,
            config: DraftLeaf::open(&dir, PART_CONFIG, uid)?,
            metadata: DraftLeaf::open(&dir, METADATA, uid)?,
            dir,
        };
        self.check_voice_draft(&draft)?;
        Ok(draft)
    }

    fn check_voice_draft(&self, draft: &VoiceDraft) -> Result<(), CaptureError> {
        check_inode(&draft.store, &self.store.root)?;
        let root = self.voice_root()?;
        let uid = self.store.uid;
        recheck_protected_directory(&draft.dir, &root, Path::new(&draft.id.to_string()), uid)?;
        // Compare both configuration names against the same pinned inode and
        // version. Only this pair intentionally has a second hard link.
        for (name, held, links) in [
            (STAGED_VOICE_MODEL, &draft.model, 1),
            (PART_CONFIG, &draft.config, 2),
            (CONFIG, &draft.config, 2),
            (METADATA, &draft.metadata, 1),
        ] {
            let (current, metadata) = file_handle(&draft.dir, Path::new(name), uid)?;
            if metadata.nlink() != links {
                return Err(CaptureError::UnsafeFile);
            }
            check_version(&current, &held.version)?;
        }
        self.check_lock()
    }

    /// Publish only the exact draft held during successful provider validation.
    pub fn commit_voice(&self, lease: &WriterLease, draft: VoiceDraft) -> Result<(), InstallError> {
        self.check_writer_lease(lease)?;
        self.check_voice_draft(&draft)
            .map_err(|error| match error {
                CaptureError::Changed | CaptureError::Missing => InstallError::Conflict,
                error => error.into(),
            })?;
        let dir = draft.dir;
        fs::renameat_with(
            &dir,
            STAGED_VOICE_MODEL,
            &dir,
            VOICE_MODEL,
            RenameFlags::NOREPLACE,
        )
        .map_err(|_| InstallError::DurabilityUnknown)?;
        fs::unlinkat(&dir, PART_CONFIG, AtFlags::empty())
            .map_err(|_| InstallError::DurabilityUnknown)?;
        sync_directory(&dir).map_err(|_| InstallError::DurabilityUnknown)
    }

    /// Remove only one guarded managed pair or draft. Its model path disappears atomically.
    pub fn remove_voice(&self, lease: &WriterLease, id: Uuid) -> Result<(), InstallError> {
        self.check_writer_lease(lease)?;
        let root = self.voice_root()?;
        let dir = self.voice_dir(&root, id)?;
        let hidden = format!(".removed-{id}");
        fs::renameat_with(
            &root,
            id.to_string().as_str(),
            &root,
            hidden.as_str(),
            RenameFlags::NOREPLACE,
        )
        .map_err(|_| InstallError::Conflict)?;
        let cleanup = (|| {
            for leaf in [
                VOICE_MODEL,
                STAGED_VOICE_MODEL,
                CONFIG,
                PART_CONFIG,
                METADATA,
            ] {
                match fs::unlinkat(&dir, leaf, AtFlags::empty()) {
                    Ok(()) | Err(Errno::NOENT) => {}
                    Err(error) => return Err(open_error(error)),
                }
            }
            fs::unlinkat(&root, hidden.as_str(), AtFlags::REMOVEDIR).map_err(open_error)?;
            sync_directory(&root)
        })();
        cleanup.map_err(|_| InstallError::DurabilityUnknown)
    }
}

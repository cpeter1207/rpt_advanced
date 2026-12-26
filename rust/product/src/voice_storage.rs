//! Off-thread voicemail storage. Metadata selects only complete, synced recordings.

use rpt_advanced_core::config::resources::candidate::ResourceId;
use rptadv_peer_support::working_files::transaction::new_identity;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicUsize, Ordering},
    },
};

#[path = "voice_storage/codec.rs"]
mod codec;
#[cfg(test)]
pub(crate) use codec::{decode_cache, encode_cache};
pub use codec::{decode_clip, encode_clip};

#[cfg(test)]
#[path = "voice_storage_tests.rs"]
mod tests;
#[cfg(test)]
use codec::Page;

/// Stable account mailbox identity assigned by the controller.
pub type MailboxId = ResourceId;
/// Opaque message UUID assigned by the controller.
pub type MessageId = ResourceId;

/// Public inbox metadata. Audio is available through a separate authorized resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Opaque message UUID.
    pub id: MessageId,
    /// Exact mailbox owner.
    pub mailbox: MailboxId,
    /// Authenticated sender.
    pub sender: MailboxId,
    /// UTC time at deposit, in milliseconds since the Unix epoch.
    pub received_at_ms: u64,
    /// Recording duration in milliseconds.
    pub duration_ms: u64,
    /// True until a playback completes.
    pub unread: bool,
    /// True for messages in Saved, protected from automatic expiry.
    pub saved: bool,
}

/// Independent recording quota and optional expiry. No automatic eviction at capacity.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Maximum bytes of Ogg Opus recordings in all mailboxes.
    pub max_bytes: u64,
    /// Maximum number of recordings in all mailboxes.
    pub max_messages: usize,
    /// Maximum length of one recording.
    pub max_duration_seconds: u32,
    /// Time after receipt when inbox messages expire, or None to retain them.
    pub retention_ms: Option<u64>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 256 * 1024 * 1024,
            max_messages: 4096,
            max_duration_seconds: 120,
            retention_ms: None,
        }
    }
}

/// Storage errors omit protected paths and identity data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Invalid or unsupported recording.
    Invalid,
    /// Storage codec or exclusive store unavailable.
    Unavailable,
    /// Storage could not be read or durably changed.
    Storage,
    /// The configured recording quota has been reached.
    Full,
    /// No recording under this mailbox and message identity.
    NotFound,
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        match error.raw_os_error() {
            Some(libc::ENOSPC | libc::EDQUOT) => Self::Full,
            _ => Self::Storage,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    mailbox: String,
    sender: String,
    received_at_ms: u64,
    duration_ms: u64,
    unread: bool,
    saved: bool,
    bytes: u64,
}

impl Record {
    fn visible(&self, id: MessageId) -> Result<Message, Error> {
        Ok(Message {
            id,
            mailbox: self.mailbox.parse().map_err(|_| Error::Storage)?,
            sender: self.sender.parse().map_err(|_| Error::Storage)?,
            received_at_ms: self.received_at_ms,
            duration_ms: self.duration_ms,
            unread: self.unread,
            saved: self.saved,
        })
    }
}

type Records = BTreeMap<String, Record>;
const INDEX: &str = "inboxes-v1.json";
const INDEX_LIMIT: u64 = 16 * 1024 * 1024;
const PENDING_PREFIX: &str = ".pending-recording-";

/// Durable inbox owner. Call its methods outside realtime audio callbacks.
pub struct VoiceStore {
    root: PathBuf,
    limits: Limits,
    records: Mutex<Records>,
    unread: Mutex<BTreeMap<String, Weak<AtomicUsize>>>,
    _lease: File,
}

fn check_storage_directory(metadata: &fs::Metadata, owner: u32) -> Result<(), Error> {
    if !metadata.is_dir() || metadata.mode() & 0o077 != 0 || metadata.uid() != owner {
        return Err(Error::Storage);
    }
    Ok(())
}

impl VoiceStore {
    /// Open the one writer for a service-owned private directory; reclaim interrupted writes.
    pub fn open(root: PathBuf, limits: Limits) -> Result<Self, Error> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
        let metadata = fs::symlink_metadata(&root)?;
        // SAFETY: geteuid has no pointer arguments or preconditions.
        let owner = unsafe { libc::geteuid() };
        check_storage_directory(&metadata, owner)?;
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root.join(".write-lock"))?;
        // SAFETY: the live descriptor owns the advisory lock until it closes.
        if !lease.metadata()?.is_file()
            || unsafe { libc::flock(lease.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
        {
            return Err(Error::Unavailable);
        }
        let records: Records = match read_regular(&root.join(INDEX), INDEX_LIMIT) {
            Ok(json) => serde_json::from_slice(&json).map_err(|_| Error::Storage)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Records::new(),
            Err(error) => return Err(error.into()),
        };
        for (id, record) in &records {
            if !is_uuid(id) || !is_uuid(&record.mailbox) || !is_uuid(&record.sender) {
                return Err(Error::Storage);
            }
            let file = fs::symlink_metadata(root.join(format!("{id}.opus")))?;
            if !file.is_file() || file.len() != record.bytes {
                return Err(Error::Storage);
            }
        }
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name == ".pending-index"
                || name.strip_prefix(PENDING_PREFIX).is_some_and(is_uuid)
                || name
                    .strip_suffix(".opus")
                    .is_some_and(|id| is_uuid(id) && !records.contains_key(id))
            {
                fs::remove_file(entry.path())?;
            }
        }
        // Persist reclaimed entries and the store's entry in its parent directory.
        for directory in root.ancestors().take(2) {
            File::open(directory)?.sync_all()?;
        }
        Ok(Self {
            root,
            limits,
            records: Mutex::new(records),
            unread: Mutex::new(BTreeMap::new()),
            _lease: lease,
        })
    }

    /// Maximum recording duration expressed in frames at the 48 kHz controller rate.
    pub fn maximum_recording_frames(&self) -> usize {
        (self
            .limits
            .max_duration_seconds
            .min(codec::MAX_SECONDS as u32) as usize)
            * 48_000
    }

    /// Record an authenticated deposit. An interrupted publication cannot displace an existing item.
    pub fn deposit(
        &self,
        mailbox: MailboxId,
        sender: MailboxId,
        rate: u32,
        samples: &[f32],
        now_ms: u64,
    ) -> Result<Message, Error> {
        let duration_ms = duration(rate, samples, self.limits.max_duration_seconds)?;
        let encoded = encode_clip(rate, samples)?;
        let id = next_id()?;
        let key = id.to_string();
        let record = Record {
            mailbox: mailbox.to_string(),
            sender: sender.to_string(),
            received_at_ms: now_ms,
            duration_ms,
            unread: true,
            saved: false,
            bytes: encoded.len() as u64,
        };
        let mut records = self.current(now_ms)?;
        let bytes = records
            .values()
            .fold(record.bytes, |sum, item| sum.saturating_add(item.bytes));
        if records.len() >= self.limits.max_messages || bytes > self.limits.max_bytes {
            return Err(Error::Full);
        }
        let target = self.root.join(format!("{key}.opus"));
        publish_recording(&self.root, &target, &encoded)?;
        let mut next = records.clone();
        let message = record.visible(id)?;
        next.insert(key.clone(), record);
        if let Err(error) = self.commit(&mut records, next) {
            // Keep complete audio if rename succeeded but sync is uncertain.
            if !records.contains_key(&key) {
                self.reclaim([key]);
            }
            return Err(error);
        }
        Ok(message)
    }

    /// List only the authenticated mailbox's recordings, newest first.
    pub fn list(&self, mailbox: MailboxId, now_ms: u64) -> Result<Vec<Message>, Error> {
        let mailbox = mailbox.to_string();
        let records = self.current(now_ms)?;
        let mut messages = Vec::new();
        for (id, record) in records.iter().filter(|(_, item)| item.mailbox == mailbox) {
            messages.push(record.visible(id.parse().map_err(|_| Error::Storage)?)?);
        }
        messages.sort_unstable_by_key(|item| std::cmp::Reverse((item.received_at_ms, item.id)));
        Ok(messages)
    }

    /// Count unread messages in the authenticated mailbox.
    pub fn unread(&self, mailbox: MailboxId, now_ms: u64) -> Result<usize, Error> {
        let mailbox = mailbox.to_string();
        Ok(self
            .current(now_ms)?
            .values()
            .filter(|item| item.mailbox == mailbox && item.unread)
            .count())
    }

    /// Register a realtime-readable unread count for a mailbox.
    ///
    /// Initialize on a storage worker. Runtime callbacks may load the returned counter
    /// without taking a lock. Retention is advanced by off-thread store operations.
    pub fn observe_unread(
        &self,
        mailbox: MailboxId,
        now_ms: u64,
    ) -> Result<Arc<AtomicUsize>, Error> {
        let key = mailbox.to_string();
        let records = self.current(now_ms)?;
        let mut observers = self.unread.lock().map_err(|_| Error::Storage)?;
        if let Some(count) = observers.get(&key).and_then(Weak::upgrade) {
            return Ok(count);
        }
        let count = Arc::new(AtomicUsize::new(
            records
                .values()
                .filter(|item| item.unread && item.mailbox == key)
                .count(),
        ));
        observers.insert(key, Arc::downgrade(&count));
        Ok(count)
    }

    /// Fetch the complete Ogg Opus object without marking it read.
    pub fn audio(&self, mailbox: MailboxId, id: MessageId, now_ms: u64) -> Result<Vec<u8>, Error> {
        let records = self.current(now_ms)?;
        let key = id.to_string();
        let record = owned(&records, mailbox, &key)?;
        let data = read_regular(&self.root.join(format!("{key}.opus")), record.bytes)?;
        if data.len() as u64 != record.bytes {
            return Err(Error::Storage);
        }
        Ok(data)
    }

    /// Mark a message read after complete playback.
    pub fn mark_played(&self, mailbox: MailboxId, id: MessageId, now_ms: u64) -> Result<(), Error> {
        self.change(mailbox, id, now_ms, |record| {
            std::mem::replace(&mut record.unread, false)
        })
    }

    /// Move a message to Saved and exempt it from automatic expiry.
    pub fn save(&self, mailbox: MailboxId, id: MessageId, now_ms: u64) -> Result<(), Error> {
        self.change(mailbox, id, now_ms, |record| {
            !std::mem::replace(&mut record.saved, true)
        })
    }

    /// Delete an authenticated mailbox's message and retire its audio after syncing the index.
    pub fn delete(&self, mailbox: MailboxId, id: MessageId, now_ms: u64) -> Result<(), Error> {
        let mut records = self.current(now_ms)?;
        let key = id.to_string();
        owned(&records, mailbox, &key)?;
        let mut next = records.clone();
        next.remove(&key);
        self.commit(&mut records, next)?;
        self.reclaim([key]);
        Ok(())
    }

    fn change(
        &self,
        mailbox: MailboxId,
        id: MessageId,
        now_ms: u64,
        change: impl FnOnce(&mut Record) -> bool,
    ) -> Result<(), Error> {
        let mut records = self.current(now_ms)?;
        let key = id.to_string();
        owned(&records, mailbox, &key)?;
        let mut next = records.clone();
        if change(next.get_mut(&key).expect("ownership checked")) {
            self.commit(&mut records, next)?;
        }
        Ok(())
    }

    fn current(&self, now_ms: u64) -> Result<MutexGuard<'_, Records>, Error> {
        let mut records = self.records.lock().map_err(|_| Error::Storage)?;
        if let Some(age) = self.limits.retention_ms {
            let expired: Vec<_> = records
                .iter()
                .filter(|(_, item)| {
                    !item.saved && now_ms.saturating_sub(item.received_at_ms) >= age
                })
                .map(|(key, _)| key.clone())
                .collect();
            if !expired.is_empty() {
                let mut next = records.clone();
                expired.iter().for_each(|key| {
                    next.remove(key);
                });
                self.commit(&mut records, next)?;
                self.reclaim(expired);
            }
        }
        Ok(records)
    }

    fn commit(&self, records: &mut Records, replacement: Records) -> Result<(), Error> {
        let data = serde_json::to_vec(&replacement).map_err(|_| Error::Storage)?;
        if data.len() as u64 > INDEX_LIMIT {
            return Err(Error::Full);
        }
        let pending = self.root.join(".pending-index");
        let result = (|| {
            write_new(&pending, &data)?;
            fs::rename(&pending, self.root.join(INDEX))
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(pending);
            return Err(error.into());
        }
        // Adopt the published index even if directory sync reports an error.
        *records = replacement;
        self.refresh_unread(records);
        sync_directory(&self.root).map_err(Error::from)
    }

    fn refresh_unread(&self, records: &Records) {
        let mut observers = self
            .unread
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut counts = None;
        observers.retain(|mailbox, observer| {
            let Some(observer) = observer.upgrade() else {
                return false;
            };
            let counts = counts.get_or_insert_with(|| {
                let mut counts = BTreeMap::<_, usize>::new();
                for record in records.values().filter(|item| item.unread) {
                    *counts.entry(record.mailbox.as_str()).or_default() += 1;
                }
                counts
            });
            observer.store(
                counts.get(mailbox.as_str()).copied().unwrap_or(0),
                Ordering::Relaxed,
            );
            true
        });
    }

    fn reclaim(&self, keys: impl IntoIterator<Item = String>) {
        for key in keys {
            let _ = fs::remove_file(self.root.join(format!("{key}.opus")));
        }
        // Index deletion was already synced. A leftover file is an orphan, not visible audio.
        let _ = File::open(&self.root).and_then(|dir| dir.sync_all());
    }
}

fn owned<'a>(records: &'a Records, mailbox: MailboxId, key: &str) -> Result<&'a Record, Error> {
    records
        .get(key)
        .filter(|item| item.mailbox == mailbox.to_string())
        .ok_or(Error::NotFound)
}

fn next_id() -> Result<ResourceId, Error> {
    new_identity()
        .map_err(|_| Error::Unavailable)?
        .to_string()
        .parse()
        .map_err(|_| Error::Unavailable)
}

fn is_uuid(text: &str) -> bool {
    text.parse::<ResourceId>()
        .is_ok_and(|id| id.to_string() == text)
}

fn duration(rate: u32, samples: &[f32], max_seconds: u32) -> Result<u64, Error> {
    if !(8_000..=192_000).contains(&rate)
        || samples.is_empty()
        || samples.len() as u64 > u64::from(max_seconds) * u64::from(rate)
    {
        return Err(Error::Invalid);
    }
    Ok((samples.len() as u64 * 1000).div_ceil(u64::from(rate)))
}

fn read_regular(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.mode() & 0o077 != 0 || metadata.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid protected recording file",
        ));
    }
    read_at_file_size(&mut file, metadata.len())
}

/// Read the previously checked file length and reject a length change during the read.
pub(crate) fn read_at_file_size(source: &mut dyn Read, length: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    source
        .take(length.saturating_add(1))
        .read_to_end(&mut data)?;
    if data.len() as u64 != length {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete recording file",
        ));
    }
    Ok(data)
}

/// Durably publish a fresh recording at a caller-selected protected path.
/// The caller owns the directory and may select the recording only after success.
pub fn publish_recording(root: &Path, target: &Path, data: &[u8]) -> Result<(), Error> {
    if target.parent() != Some(root) || target.extension().is_none_or(|value| value != "opus") {
        return Err(Error::Invalid);
    }
    let pending = root.join(format!("{PENDING_PREFIX}{}", next_id()?));
    let mut linked = false;
    let result = (|| {
        write_new(&pending, data)?;
        fs::hard_link(&pending, target)?;
        linked = true;
        fs::remove_file(&pending)?;
        sync_directory(root)
    })();
    if result.is_err() {
        let _ = fs::remove_file(pending);
        if linked {
            let _ = fs::remove_file(target);
        }
    }
    result.map_err(Error::from)
}

fn sync_directory(root: &Path) -> io::Result<()> {
    #[cfg(test)]
    tests::check_directory_sync(root)?;
    File::open(root)?.sync_all()
}

fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(data)?;
    file.sync_all()
}

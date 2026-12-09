use super::*;
use std::{cell::Cell, os::unix::fs::PermissionsExt};

thread_local! {
    static FAIL_DIRECTORY_SYNC_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
}

pub(super) fn check_directory_sync(root: &Path) -> io::Result<()> {
    let Some(remaining) = FAIL_DIRECTORY_SYNC_AFTER.take() else {
        return Ok(());
    };
    if remaining != 0 {
        FAIL_DIRECTORY_SYNC_AFTER.set(Some(remaining - 1));
        return Ok(());
    }
    // O_PATH opens the fixture directory but cannot sync it, so Linux returns EBADF.
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
        .open(root)?
        .sync_all()
}

#[test]
fn recording_read_rejects_growth_or_truncation_from_the_observed_file_size() {
    let recording = b"recording";
    let size = recording.len() as u64;
    assert_eq!(
        read_at_file_size(&mut recording.as_slice(), size).unwrap(),
        recording
    );
    for changed in [size - 1, size + 1] {
        assert_eq!(
            read_at_file_size(&mut recording.as_slice(), changed)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}

fn scratch() -> PathBuf {
    let root = std::env::temp_dir().join(format!("rpt-voice-test-{}", next_id().unwrap()));
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    root
}

#[test]
fn private_voice_directory_requires_the_configured_service_owner() {
    let root = scratch();
    let metadata = fs::symlink_metadata(&root).unwrap();
    assert!(check_storage_directory(&metadata, metadata.uid()).is_ok());
    assert!(matches!(
        check_storage_directory(&metadata, metadata.uid().wrapping_add(1)),
        Err(Error::Storage)
    ));
    fs::remove_dir(root).unwrap();
}

#[test]
fn stores_mono_bounded_vbr_and_round_trips_exact_duration() {
    let input: Vec<_> = (0..7177)
        .map(|i| {
            if i < 2000 {
                0.0
            } else {
                (i as f32 * 0.071).sin() * 0.4
            }
        })
        .collect();
    let encoded = encode_clip(16_000, &input).unwrap();
    let mut sizes = std::collections::BTreeSet::new();
    let mut offset = 0;
    while offset < encoded.len() {
        let page = Page::read(&encoded, &mut offset).unwrap();
        if page.sequence > 1 {
            assert!(page.sizes.iter().all(|&size| size > 0 && size <= 160));
            sizes.extend(page.sizes.iter().copied());
        }
    }
    assert!(sizes.len() > 1);
    let decoded = decode_clip(&encoded, 22_000).unwrap();
    assert_eq!(decoded.rate, 48_000);
    assert_eq!(decoded.samples.len(), input.len() * 3);
    assert!(
        decoded
            .samples
            .iter()
            .all(|s| s.is_finite() && s.abs() <= 1.0)
    );
    assert!(decoded.samples.iter().any(|s| s.abs() > 0.2));
    assert!(decode_clip(&encoded, decoded.samples.len() - 1).is_err());
    assert!(decode_clip(&encoded[..encoded.len() - 1], 22_000).is_err());
}

#[test]
fn stores_non_native_voice_rates_at_the_controller_playout_rate() {
    for (source_rate, frames) in [(22_050, 221_usize), (44_100, 8_820)] {
        let source: Vec<_> = (0..frames)
            .map(|frame| (frame as f32 * 0.071).sin() * 0.45)
            .collect();
        let playout_frames = (frames * 48_000).div_ceil(source_rate as usize);
        let voicemail = encode_clip(source_rate, &source).unwrap();
        let cache_key = [0x42; 32];
        let speech = encode_cache(source_rate, &source, &cache_key).unwrap();

        for decoded in [
            decode_clip(&voicemail, playout_frames).unwrap(),
            decode_cache(&speech, playout_frames, &cache_key).unwrap(),
        ] {
            assert_eq!(decoded.rate, 48_000);
            assert_eq!(decoded.samples.len(), playout_frames);
            assert!(decoded.samples.iter().all(|sample| sample.abs() <= 1.0));
            assert!(decoded.samples.iter().any(|sample| sample.abs() > 0.2));
        }
        assert!(decode_cache(&speech, playout_frames, &[0; 32]).is_err());
    }
}

#[test]
fn only_playback_completion_changes_unread_and_save_exempts_expiration() {
    let root = scratch();
    let limits = Limits {
        retention_ms: Some(100),
        ..Limits::default()
    };
    let owner = next_id().unwrap();
    let sender = next_id().unwrap();
    let store = VoiceStore::open(root.clone(), limits).unwrap();
    let count = store.observe_unread(owner, 40).unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 0);
    assert_eq!(store.maximum_recording_frames(), 120 * 48_000);
    let retained = store.deposit(owner, sender, 8000, &[0.2; 240], 50).unwrap();
    let expiring = store.deposit(owner, sender, 8000, &[0.4; 240], 50).unwrap();
    assert_eq!(store.unread(owner, 60).unwrap(), 2);
    assert_eq!(count.load(Ordering::Relaxed), 2);
    assert_eq!(store.audio(sender, retained.id, 60), Err(Error::NotFound));
    assert!(store.audio(owner, retained.id, 60).is_ok());
    assert_eq!(store.unread(owner, 60).unwrap(), 2);
    store.mark_played(owner, retained.id, 60).unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 1);
    store.save(owner, retained.id, 60).unwrap();
    assert_eq!(store.unread(owner, 60).unwrap(), 1);
    drop(store);
    let store = VoiceStore::open(root.clone(), limits).unwrap();
    let count = store.observe_unread(owner, 90).unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(store.unread(owner, 160).unwrap(), 0);
    assert_eq!(count.load(Ordering::Relaxed), 0);
    let remaining = store.list(owner, 160).unwrap();
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0].saved && !remaining[0].unread);
    assert_eq!(store.audio(owner, expiring.id, 160), Err(Error::NotFound));
    store.delete(owner, retained.id, 160).unwrap();
    assert!(store.list(owner, 161).unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_publish_and_full_quota_keep_existing_mail() {
    for cause in [libc::ENOSPC, libc::EDQUOT] {
        assert_eq!(
            Error::from(io::Error::from_raw_os_error(cause)),
            Error::Full
        );
    }
    let root = scratch();
    let owner = next_id().unwrap();
    let store = VoiceStore::open(
        root.clone(),
        Limits {
            max_messages: 1,
            ..Limits::default()
        },
    )
    .unwrap();
    let first = store.deposit(owner, owner, 48000, &[0.2; 960], 1).unwrap();
    assert_eq!(
        store.deposit(owner, owner, 48000, &[0.3; 960], 2),
        Err(Error::Full)
    );
    let audio = store.audio(owner, first.id, 2).unwrap();
    drop(store);

    let store = VoiceStore::open(
        root.clone(),
        Limits {
            max_bytes: audio.len() as u64,
            ..Limits::default()
        },
    )
    .unwrap();
    assert_eq!(
        store.deposit(owner, owner, 48000, &[0.3; 960], 2),
        Err(Error::Full)
    );
    drop(store);

    let store = VoiceStore::open(root.clone(), Limits::default()).unwrap();
    let index = root.join(INDEX);
    let published = fs::read(&index).unwrap();
    fs::create_dir(root.join(".pending-index")).unwrap();
    assert_eq!(
        store.deposit(owner, owner, 48000, &[0.3; 960], 2),
        Err(Error::Storage)
    );
    assert_eq!(store.delete(owner, first.id, 2), Err(Error::Storage));
    assert_eq!(fs::read(index).unwrap(), published);
    assert_eq!(
        store.list(owner, 2).unwrap().as_slice(),
        std::slice::from_ref(&first)
    );
    assert_eq!(store.audio(owner, first.id, 2).unwrap(), audio);
    let recordings = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "opus")
        })
        .collect::<Vec<_>>();
    assert_eq!(recordings, [root.join(format!("{}.opus", first.id))]);
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn directory_sync_failure_reclaims_only_unselected_recordings() {
    let root = scratch();
    let owner = next_id().unwrap();
    let store = VoiceStore::open(root.clone(), Limits::default()).unwrap();
    let first = store.deposit(owner, owner, 48_000, &[0.2; 960], 1).unwrap();
    let audio = store.audio(owner, first.id, 1).unwrap();
    let unread = store.observe_unread(owner, 1).unwrap();
    let directory_entries = fs::read_dir(&root).unwrap().count();

    // The audio directory sync failed after linking and before index publication.
    FAIL_DIRECTORY_SYNC_AFTER.set(Some(0));
    assert_eq!(
        store.deposit(owner, owner, 48_000, &[0.3; 480], 2),
        Err(Error::Storage)
    );
    assert_eq!(FAIL_DIRECTORY_SYNC_AFTER.get(), None);
    assert_eq!(
        store.list(owner, 2).unwrap().as_slice(),
        std::slice::from_ref(&first)
    );
    assert_eq!(store.audio(owner, first.id, 2).unwrap(), audio);
    assert_eq!(unread.load(Ordering::Acquire), 1);
    assert_eq!(fs::read_dir(&root).unwrap().count(), directory_entries);

    // The audio sync succeeded. The next sync fails after the index rename.
    FAIL_DIRECTORY_SYNC_AFTER.set(Some(1));
    assert_eq!(
        store.deposit(owner, owner, 48_000, &[0.3; 480], 3),
        Err(Error::Storage)
    );
    assert_eq!(FAIL_DIRECTORY_SYNC_AFTER.get(), None);
    let selected = store.list(owner, 3).unwrap();
    assert_eq!(selected.len(), 2);
    assert_eq!(selected[1], first);
    assert_eq!(selected[0].received_at_ms, 3);
    assert_eq!(selected[0].duration_ms, 10);
    assert_eq!(unread.load(Ordering::Acquire), 2);
    assert_eq!(fs::read_dir(&root).unwrap().count(), directory_entries + 1);

    drop(store);
    let recovered = VoiceStore::open(root.clone(), Limits::default()).unwrap();
    assert_eq!(recovered.list(owner, 3).unwrap(), selected);
    assert_eq!(recovered.audio(owner, first.id, 3).unwrap(), audio);
    let newest_audio = recovered.audio(owner, selected[0].id, 3).unwrap();
    assert_eq!(decode_clip(&newest_audio, 480).unwrap().samples.len(), 480);
    drop(recovered);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn oversized_index_cannot_replace_the_last_readable_mailbox_index() {
    let root = scratch();
    let store = VoiceStore::open(root.clone(), Limits::default()).unwrap();
    let owner = next_id().unwrap();
    let existing = store.deposit(owner, owner, 48_000, &[0.2; 960], 1).unwrap();
    let saved = fs::read(root.join(INDEX)).unwrap();
    let mut records = store.records.lock().unwrap();
    let record = records.values().next().unwrap().clone();
    // Every row has a fixed-length UUID and the same encoded metadata as the existing row.
    let rows = INDEX_LIMIT as usize / (saved.len() - 1) + 1;
    let replacement = (0..rows)
        .map(|index| {
            (
                format!("00000000-0000-4000-8000-{index:012x}"),
                record.clone(),
            )
        })
        .collect();
    assert_eq!(store.commit(&mut records, replacement), Err(Error::Full));
    assert_eq!(records.len(), 1);
    drop(records);
    assert_eq!(fs::read(root.join(INDEX)).unwrap(), saved);
    assert_eq!(store.list(owner, 2).unwrap().as_slice(), [existing]);
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn startup_reclaims_interrupted_writes_only_after_the_previous_writer_exits() {
    let root = scratch();
    let limits = Limits::default();
    let owner = next_id().unwrap();
    let store = VoiceStore::open(root.clone(), limits).unwrap();
    let message = store
        .deposit(owner, owner, 48_000, &[0.25; 960], 10)
        .unwrap();
    let audio = store.audio(owner, message.id, 10).unwrap();

    let pending_index = root.join(".pending-index");
    let pending_audio = root.join(format!("{PENDING_PREFIX}{}", next_id().unwrap()));
    let orphan = root.join(format!("{}.opus", next_id().unwrap()));
    let announcement = root.join(format!("announcement-{}.opus", next_id().unwrap()));
    let subdirectory = root.join("announcements");
    fs::write(&pending_index, b"{").unwrap();
    fs::write(&pending_audio, &audio).unwrap();
    fs::write(&orphan, &audio).unwrap();
    fs::write(&announcement, &audio).unwrap();
    fs::create_dir(&subdirectory).unwrap();

    let interrupted = [&pending_index, &pending_audio, &orphan];
    assert!(matches!(
        VoiceStore::open(root.clone(), limits),
        Err(Error::Unavailable)
    ));
    assert!(interrupted.iter().all(|path| path.is_file()));
    drop(store);

    let lock = root.join(".write-lock");
    fs::remove_file(&lock).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&lock)
            .status()
            .unwrap()
            .success(),
    );
    assert!(matches!(
        VoiceStore::open(root.clone(), limits),
        Err(Error::Unavailable)
    ));
    assert!(interrupted.iter().all(|path| path.is_file()));
    fs::remove_file(lock).unwrap();

    let recovered = VoiceStore::open(root.clone(), limits).unwrap();
    assert!(interrupted.iter().all(|path| !path.exists()));
    assert_eq!(recovered.list(owner, 11).unwrap(), [message.clone()]);
    assert_eq!(recovered.audio(owner, message.id, 11).unwrap(), audio);
    assert_eq!(fs::read(announcement).unwrap(), audio);
    assert!(subdirectory.is_dir());
    drop(recovered);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn startup_preserves_recordings_when_the_selected_index_is_inconsistent() {
    let root = scratch();
    let limits = Limits::default();
    let owner = next_id().unwrap();
    let store = VoiceStore::open(root.clone(), limits).unwrap();
    let message = store
        .deposit(owner, owner, 48_000, &[0.25; 960], 10)
        .unwrap();
    let audio = store.audio(owner, message.id, 10).unwrap();
    drop(store);

    let index = root.join(INDEX);
    let original = fs::read(&index).unwrap();
    let records: Records = serde_json::from_slice(&original).unwrap();
    let key = message.id.to_string();
    let recording = root.join(format!("{key}.opus"));
    let pending = root.join(".pending-index");
    fs::write(&pending, b"interrupted save").unwrap();

    let record = records[&key].clone();
    let invalid_message = BTreeMap::from([("invalid".to_owned(), record.clone())]);
    let invalid_mailbox = BTreeMap::from([(
        key.clone(),
        Record {
            mailbox: "invalid".into(),
            ..record.clone()
        },
    )]);
    let invalid_sender = BTreeMap::from([(
        key.clone(),
        Record {
            sender: "invalid".into(),
            ..record
        },
    )]);
    for records in [invalid_message, invalid_mailbox, invalid_sender] {
        let invalid = serde_json::to_vec(&records).unwrap();
        fs::write(&index, &invalid).unwrap();
        assert!(matches!(
            VoiceStore::open(root.clone(), limits),
            Err(Error::Storage)
        ));
        assert_eq!(fs::read(&index).unwrap(), invalid);
        assert_eq!(fs::read(&recording).unwrap(), audio);
        assert!(pending.is_file());
    }

    fs::write(&index, original).unwrap();
    let truncated = &audio[..audio.len() - 1];
    fs::write(&recording, truncated).unwrap();
    assert!(matches!(
        VoiceStore::open(root.clone(), limits),
        Err(Error::Storage)
    ));
    assert_eq!(fs::read(&recording).unwrap(), truncated);
    assert!(pending.is_file());
    fs::write(&recording, &audio).unwrap();

    let recovered = VoiceStore::open(root.clone(), limits).unwrap();
    assert!(!pending.exists());
    assert_eq!(recovered.list(owner, 11).unwrap(), [message]);
    drop(recovered);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn recording_publication_preserves_the_first_file_after_a_collision() {
    let root = scratch();
    let target = root.join("announcement.opus");
    let nested = root.join("other");
    fs::create_dir(&nested).unwrap();
    let original = encode_clip(48_000, &[0.2; 960]).unwrap();
    let replacement = encode_clip(48_000, &[0.4; 480]).unwrap();
    publish_recording(&root, &target, &original).unwrap();

    for invalid in [
        nested.join("announcement.opus"),
        root.join("announcement.wav"),
    ] {
        assert_eq!(
            publish_recording(&root, &invalid, &replacement),
            Err(Error::Invalid)
        );
        assert!(!invalid.exists());
    }
    assert_eq!(
        publish_recording(&root, &target, &replacement),
        Err(Error::Storage)
    );
    assert_eq!(fs::read(&target).unwrap(), original);
    assert_eq!(
        fs::read_dir(&root).unwrap().count(),
        2,
        "pending file was left behind"
    );
    let new_target = root.join("replacement.opus");
    publish_recording(&root, &new_target, &replacement).unwrap();
    assert_eq!(fs::read(new_target).unwrap(), replacement);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn mailbox_recovery_waits_for_a_private_regular_index_within_its_budget() {
    let root = scratch();
    let owner = next_id().unwrap();
    let store = VoiceStore::open(root.clone(), Limits::default()).unwrap();
    let message = store
        .deposit(owner, owner, 48_000, &[0.25; 960], 10)
        .unwrap();
    let audio = store.audio(owner, message.id, 10).unwrap();
    drop(store);
    let index = root.join(INDEX);
    let original = fs::read(&index).unwrap();
    let recording = root.join(format!("{}.opus", message.id));
    let pending = root.join(".pending-index");
    fs::write(&pending, b"unpublished").unwrap();

    let assert_preserved = || {
        assert!(matches!(
            VoiceStore::open(root.clone(), Limits::default()),
            Err(Error::Storage)
        ));
        assert_eq!(fs::read(&recording).unwrap(), audio);
        assert_eq!(fs::read(&pending).unwrap(), b"unpublished");
    };
    for (path, shared, private) in [(&root, 0o750, 0o700), (&index, 0o640, 0o600)] {
        fs::set_permissions(path, fs::Permissions::from_mode(shared)).unwrap();
        assert_preserved();
        fs::set_permissions(path, fs::Permissions::from_mode(private)).unwrap();
    }

    // Whitespace keeps the index valid JSON while taking it exactly one byte over budget.
    let mut file = OpenOptions::new().append(true).open(&index).unwrap();
    let padding = INDEX_LIMIT + 1 - original.len() as u64;
    io::copy(&mut io::repeat(b' ').take(padding), &mut file).unwrap();
    assert_preserved();
    file.set_len(original.len() as u64).unwrap();
    drop(file);

    let backup = root.join("index-backup");
    fs::rename(&index, &backup).unwrap();
    fs::create_dir(&index).unwrap();
    assert_preserved();
    fs::remove_dir(&index).unwrap();
    fs::rename(backup, index).unwrap();

    let recovered = VoiceStore::open(root.clone(), Limits::default()).unwrap();
    assert!(!pending.exists());
    assert_eq!(recovered.audio(owner, message.id, 11).unwrap(), audio);
    drop(recovered);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn mailbox_counts_follow_completed_playback_and_repeat_save_is_idempotent() {
    let root = scratch();
    let limits = Limits {
        max_duration_seconds: 1,
        ..Limits::default()
    };
    let store = VoiceStore::open(root.clone(), limits).unwrap();
    let alice = next_id().unwrap();
    let bob = next_id().unwrap();
    let alice_count = store.observe_unread(alice, 0).unwrap();
    let bob_count = store.observe_unread(bob, 0).unwrap();
    let audio = vec![0.2; 8001];
    assert_eq!(
        store.deposit(alice, bob, 8000, &audio, 1),
        Err(Error::Invalid)
    );
    assert_eq!(alice_count.load(Ordering::Relaxed), 0);
    assert!(store.list(alice, 1).unwrap().is_empty());

    let first = store.deposit(alice, bob, 8000, &audio[..8000], 2).unwrap();
    assert_eq!(first.duration_ms, 1000);
    store.deposit(bob, alice, 8000, &audio[..160], 3).unwrap();
    assert_eq!(store.unread(alice, 3).unwrap(), 1);
    assert_eq!(bob_count.load(Ordering::Relaxed), 1);
    drop(bob_count);

    store.mark_played(alice, first.id, 4).unwrap();
    store.save(alice, first.id, 4).unwrap();
    assert_eq!(alice_count.load(Ordering::Relaxed), 0);
    assert_eq!(
        store
            .observe_unread(bob, 4)
            .unwrap()
            .load(Ordering::Relaxed),
        1
    );
    let index = root.join(INDEX);
    let published = File::open(&index).unwrap();
    store.mark_played(alice, first.id, 5).unwrap();
    store.save(alice, first.id, 5).unwrap();
    assert_eq!(
        fs::metadata(index).unwrap().ino(),
        published.metadata().unwrap().ino()
    );
    drop(store);

    let reopened = VoiceStore::open(root.clone(), limits).unwrap();
    assert_eq!(reopened.unread(bob, 6).unwrap(), 1);
    let messages = reopened.list(alice, 6).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].id, first.id);
    assert!(messages[0].saved && !messages[0].unread);
    drop(reopened);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn incomplete_recording_stays_unread_and_plays_after_repair() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let root = scratch();
    let owner = next_id().unwrap();
    let store = VoiceStore::open(root.clone(), Limits::default()).unwrap();
    let message = store
        .deposit(owner, owner, 48_000, &[0.25; 960], 10)
        .unwrap();
    let count = store.observe_unread(owner, 10).unwrap();
    let recording = root.join(format!("{}.opus", message.id));
    // An operator's backup can retain a legacy filesystem encoding.
    let backup = root.join(OsStr::from_bytes(b"r\xe9paration.opus"));
    fs::rename(&recording, &backup).unwrap();
    let original = fs::read(&backup).unwrap();
    write_new(&recording, &original[..original.len() - 1]).unwrap();

    assert_eq!(store.audio(owner, message.id, 11), Err(Error::Storage));
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(store.list(owner, 11).unwrap(), [message.clone()]);
    drop(store);

    fs::remove_file(&recording).unwrap();
    fs::create_dir(&recording).unwrap();
    assert!(matches!(
        VoiceStore::open(root.clone(), Limits::default()),
        Err(Error::Storage)
    ));
    fs::remove_dir(&recording).unwrap();
    fs::copy(&backup, recording).unwrap();
    let repaired = VoiceStore::open(root.clone(), Limits::default()).unwrap();
    assert_eq!(fs::read(backup).unwrap(), original);
    assert_eq!(repaired.unread(owner, 12).unwrap(), 1);
    let audio = repaired.audio(owner, message.id, 12).unwrap();
    assert_eq!(decode_clip(&audio, 960).unwrap().samples.len(), 960);
    repaired.mark_played(owner, message.id, 13).unwrap();
    assert_eq!(repaired.unread(owner, 13).unwrap(), 0);
    drop(repaired);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn opening_a_relocated_store_through_a_symlink_leaves_its_files_untouched() {
    let root = scratch();
    let relocated = root.join("relocated");
    DirBuilder::new().mode(0o700).create(&relocated).unwrap();
    let pending = relocated.join(".pending-index");
    fs::write(&pending, b"unpublished").unwrap();
    let alias = root.join("controller.voice-messaging");
    std::os::unix::fs::symlink(&relocated, &alias).unwrap();

    assert!(matches!(
        VoiceStore::open(alias, Limits::default()),
        Err(Error::Storage)
    ));
    assert_eq!(fs::read(&pending).unwrap(), b"unpublished");
    let lease = relocated.join(".write-lock");
    assert!(!lease.exists());

    let store = VoiceStore::open(relocated, Limits::default()).unwrap();
    assert!(lease.is_file());
    assert!(!pending.exists());
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

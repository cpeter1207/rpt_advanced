//! Exercise guarded capture against real protected Linux fixtures.

use super::*;
use rustix::{
    fs::{AtFlags, CWD, Mode, mkfifoat},
    process::{Uid, geteuid},
};
use std::{
    env, fs,
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink},
        net::UnixListener,
    },
    panic::catch_unwind,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

const LIMITS: CaptureLimits = CaptureLimits {
    max_paths: 8,
    max_path_bytes: 64,
    max_file_bytes: 128,
    max_total_bytes: 512,
};

/// Temporary parent and provisioned store, removed on unwind as well.
pub(super) struct Fixture {
    parent: PathBuf,
    pub(super) root: PathBuf,
}

impl Fixture {
    pub(super) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = env::temp_dir().join(format!(
            "rw-{:x}-{:x}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        directory(&parent);
        let root = parent.join("store");
        directory(&root);
        directory(&root.join("working"));
        write(&root.join("edit.lock"), b"existing lock");
        Self { parent, root }
    }

    pub(super) fn open(&self) -> WorkingFiles {
        WorkingFiles::open(&self.root).unwrap()
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join("working").join(relative)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.parent).expect("remove isolated working-files fixture");
    }
}

pub(super) fn directory(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    mode(path, 0o700);
}

pub(super) fn mode(path: &Path, permissions: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(permissions)).unwrap();
}

pub(super) fn write(path: &Path, bytes: &[u8]) {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
    mode(path, 0o600);
}

/// Bind through a short procfd path so the fixture root can exceed sun_path.
pub(super) fn bind_socket(path: &Path) -> UnixListener {
    let parent = File::open(path.parent().unwrap()).unwrap();
    let procfd = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
    UnixListener::bind(procfd.join(path.file_name().unwrap())).unwrap()
}

fn required(relative: &str) -> CapturePath {
    CapturePath::new(relative, FileRequirement::Required).unwrap()
}

fn optional(relative: &str) -> CapturePath {
    CapturePath::new(relative, FileRequirement::Optional).unwrap()
}

#[test]
fn relative_provisioning_and_store_paths_resolve_under_the_service_working_directory() {
    const CHILD: &str = "RPTADV_TEST_RELATIVE_STORE_CHILD";
    const CONFIG: &[u8] = br#"{"store_path":"store"}"#;
    if env::var_os(CHILD).is_some() {
        assert_eq!(
            read_service_provisioning(Path::new("store/../service.json")).unwrap(),
            CONFIG
        );
        let store = WorkingFiles::open(Path::new("store/../store")).unwrap();
        let sibling = WorkingFiles::open(Path::new("store")).unwrap();
        let lease = store.try_writer_lease().unwrap();
        let busy = sibling.try_writer_lease().unwrap_err();
        assert_eq!(busy, CaptureError::Busy);
        assert_eq!(busy.to_string(), "working-file lock is busy");
        drop(lease);
        assert!(sibling.try_writer_lease().is_ok());
        assert!(matches!(
            WorkingFiles::open(Path::new("")),
            Err(CaptureError::UnsafePath)
        ));
        return;
    }
    let fixture = Fixture::new();
    write(&fixture.parent.join("service.json"), CONFIG);
    // Each test process has its own working directory; other tests keep theirs.
    let status = std::process::Command::new(env::current_exe().unwrap())
        .current_dir(&fixture.parent)
        .args(["--exact", "working_files::tests::relative_provisioning_and_store_paths_resolve_under_the_service_working_directory"])
        .env(CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn provisioning_requires_a_regular_file_with_protected_permissions() {
    let fixture = Fixture::new();
    let source = fixture.parent.join("service.json");
    directory(&source);
    assert_eq!(
        read_service_provisioning(&source),
        Err(CaptureError::UnsafeFile)
    );
    fs::remove_dir(&source).unwrap();

    write(&source, b"service settings");
    mode(&source, 0o620);
    assert_eq!(
        read_service_provisioning(&source),
        Err(CaptureError::UnsafeFile)
    );
    mode(&source, 0o600);
    assert_eq!(
        read_service_provisioning(&source).unwrap(),
        b"service settings"
    );

    assert!(provisioning_owner_allowed(0, 1000));
    assert!(provisioning_owner_allowed(1000, 1000));
    assert!(!provisioning_owner_allowed(1001, 1000));
}

#[test]
fn provisioning_keeps_the_new_file_when_its_readback_changes() {
    let fixture = Fixture::new();
    let path = fixture.parent.join("service.json");
    let saved = fixture.parent.join("service.saved");
    write(&path, b"original provisioning");
    assert_eq!(
        read_service_provisioning_with(&path, || {
            fs::rename(&path, &saved).unwrap();
            write(&path, b"new provisioning");
        }),
        Err(CaptureError::Changed)
    );
    assert_eq!(fs::read(&saved).unwrap(), b"original provisioning");
    assert_eq!(
        read_service_provisioning(&path).unwrap(),
        b"new provisioning"
    );
}

#[test]
fn descriptor_exhaustion_does_not_open_or_change_provisioning() {
    const CHILD: &str = "RPTADV_TEST_PROVISIONING_WITHOUT_NEW_DESCRIPTORS";
    if env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "working_files::tests::descriptor_exhaustion_does_not_open_or_change_provisioning",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        return;
    }

    let fixture = Fixture::new();
    let path = fixture.parent.join("service.json");
    write(&path, b"existing provisioning");
    let mut original = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: only this test child changes its soft limit and restores it before returning.
    let result = unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut original), 0);
        let limited = libc::rlimit {
            rlim_cur: 0,
            rlim_max: original.rlim_max,
        };
        assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limited), 0);
        let result = read_service_provisioning(&path);
        assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &original), 0);
        result
    };
    assert_eq!(result, Err(CaptureError::Io));
    assert_eq!(
        read_service_provisioning(&path).unwrap(),
        b"existing provisioning"
    );
}

#[test]
fn pinned_read_keeps_the_byte_limit_when_metadata_reports_zero() {
    // The current test process's comm file is local, synthetic process metadata.
    let process = File::open(format!("/proc/{}", std::process::id())).unwrap();
    let handle = path_handle(&process, Path::new("comm")).unwrap();
    let metadata = handle.metadata().unwrap();
    assert_eq!(metadata.len(), 0);
    assert_eq!(
        read_pinned_regular(&handle, &metadata, 1).err(),
        Some(CaptureError::Limits)
    );
}

#[test]
fn captures_exact_owned_bytes_with_value_free_debug() {
    let fixture = Fixture::new();
    let relative = "selected-path-value";
    let payload = b"opaque-file-value\0\xff\r\n";
    let file = fixture.path(relative);
    write(&file, payload);
    let files = fixture.open();
    let path = required(relative);
    let guard = files.try_edit().unwrap();
    let snapshot = guard.capture(&[path], LIMITS).unwrap();
    assert_eq!(snapshot.file(Path::new(relative)), Some(payload.as_slice()));
    assert_eq!(snapshot.file(Path::new("absent")), None);
    assert_eq!(snapshot.file(Path::new("./selected-path-value")), None);
    guard.verify_current(&snapshot).unwrap();
    let debug = format!(
        "{files:?} {guard:?} {:?} {snapshot:?} {:?}",
        required(relative),
        snapshot.fingerprint()
    );
    assert!(!debug.contains(relative));
    assert!(!debug.contains("opaque-file-value"));
    assert!(!debug.contains(fixture.root.to_str().unwrap()));
    assert!(!debug.contains(&format!("{:?}", snapshot.fingerprint().as_bytes())));
    drop(guard);

    write(&file, b"changed on disk");
    assert_eq!(snapshot.file(Path::new(relative)), Some(payload.as_slice()));
    assert_eq!(
        fs::read(fixture.root.join("edit.lock")).unwrap(),
        b"existing lock"
    );
}

#[test]
fn fingerprints_include_only_sorted_selected_presence_and_bytes() {
    let left = Fixture::new();
    let right = Fixture::new();
    for fixture in [&left, &right] {
        write(&fixture.path("a"), b"one");
        write(&fixture.path("b"), b"two");
    }
    write(&right.path("unselected"), b"extra bytes");
    let left_files = left.open();
    let right_files = right.open();
    let left_guard = left_files.try_edit().unwrap();
    let right_guard = right_files.try_edit().unwrap();
    let selected = [required("a"), optional("b"), optional("c")];
    let fingerprint = |guard: &EditGuard<'_>, paths: &[CapturePath]| {
        guard.capture(paths, LIMITS).unwrap().fingerprint()
    };
    let original = fingerprint(&left_guard, &selected);
    assert_eq!(
        original,
        fingerprint(&right_guard, &[optional("c"), optional("b"), required("a")])
    );
    assert_ne!(
        original,
        fingerprint(&left_guard, &[required("a"), optional("b")])
    );
    assert_ne!(
        fingerprint(&left_guard, &[]),
        fingerprint(&left_guard, &[optional("c")])
    );
    for (operation, expected_same) in [
        ("edit", false),
        ("restore", true),
        ("add empty", false),
        ("remove added", true),
        ("rename", false),
        ("restore name", true),
        ("remove existing", false),
    ] {
        match operation {
            "edit" => write(&left.path("a"), b"won"),
            "restore" => write(&left.path("a"), b"one"),
            "add empty" => write(&left.path("c"), b""),
            "remove added" => fs::remove_file(left.path("c")).unwrap(),
            "rename" => fs::rename(left.path("b"), left.path("c")).unwrap(),
            "restore name" => fs::rename(left.path("c"), left.path("b")).unwrap(),
            "remove existing" => fs::remove_file(left.path("b")).unwrap(),
            _ => unreachable!(),
        }
        assert_eq!(
            fingerprint(&left_guard, &selected) == original,
            expected_same,
            "{operation}"
        );
    }
}

#[test]
fn independent_opens_are_busy_until_drop_including_unwind() {
    let fixture = Fixture::new();
    let first = fixture.open();
    let second = fixture.open();
    let guard = first.try_edit().unwrap();
    assert_eq!(first.try_edit().unwrap_err(), CaptureError::Busy);
    assert_eq!(second.try_edit().unwrap_err(), CaptureError::Busy);
    drop(guard);
    drop(second.try_edit().unwrap());

    let result = catch_unwind(|| {
        let _guard = first.try_edit().unwrap();
        assert_eq!(second.try_edit().unwrap_err(), CaptureError::Busy);
        std::panic::panic_any(42_u8);
    });
    assert_eq!(result.unwrap_err().downcast_ref::<u8>(), Some(&42));
    drop(second.try_edit().unwrap());
}

#[test]
fn writer_lease_owns_its_directory_separately_from_working_edits() {
    let fixture = Fixture::new();
    let first = fixture.open();
    let second = fixture.open();
    // The pinned inspection descriptor cannot itself hold the writer lease.
    assert_eq!(lock_exclusive(&first.root), Err(CaptureError::Io));
    let writer = first.try_writer_lease().unwrap();
    assert_eq!(format!("{writer:?}"), "WriterLease(..)");
    check_inode(&first.root, &writer.root).unwrap();
    assert!(
        rustix::io::fcntl_getfd(&writer.root)
            .unwrap()
            .contains(rustix::io::FdFlags::CLOEXEC)
    );
    assert_eq!(first.try_writer_lease().unwrap_err(), CaptureError::Busy);
    drop(second.try_edit().unwrap());
    assert_eq!(second.try_writer_lease().unwrap_err(), CaptureError::Busy);
    drop(first);
    assert_eq!(second.try_writer_lease().unwrap_err(), CaptureError::Busy);
    drop(writer);
    mode(&fixture.root, 0o750);
    assert_eq!(
        second.try_writer_lease().unwrap_err(),
        CaptureError::UnsafeFile
    );
    mode(&fixture.root, 0o700);
    drop(second.try_writer_lease().unwrap());
}

#[test]
fn protected_directory_recheck_distinguishes_retirement_from_replacement() {
    let fixture = Fixture::new();
    let store = fixture.open();
    let name = Path::new("working");
    let original = protected_directory(&store.root, name, store.uid).unwrap();
    let path = fixture.root.join(name);
    let saved = fixture.root.join("working.saved");
    let check = || recheck_protected_directory(&original, &store.root, name, store.uid);
    assert_eq!(check(), Ok(()));
    fs::rename(&path, &saved).unwrap();
    assert_eq!(check(), Err(CaptureError::Missing));
    directory(&path);
    assert_eq!(check(), Err(CaptureError::Changed));
    fs::remove_dir(path).unwrap();
    fs::rename(&saved, fixture.root.join(name)).unwrap();
    assert_eq!(check(), Ok(()));
}

#[test]
fn lock_must_be_preprovisioned_and_held_inode_remain_current() {
    let fixture = Fixture::new();
    let lock = fixture.root.join("edit.lock");
    let files = fixture.open();
    fs::remove_file(&lock).unwrap();
    assert_eq!(files.try_edit().unwrap_err(), CaptureError::Missing);
    assert!(!lock.exists());
    let other = fixture.root.join("actual-lock");
    write(&other, b"original");
    symlink(&other, &lock).unwrap();
    assert_eq!(files.try_edit().unwrap_err(), CaptureError::UnsafeFile);
    fs::remove_file(&lock).unwrap();
    write(&lock, b"original");
    mode(&lock, 0o640);
    assert_eq!(files.try_edit().unwrap_err(), CaptureError::UnsafeFile);
    mode(&lock, 0o600);

    let guard = files.try_edit().unwrap();
    let snapshot = guard.capture(&[], LIMITS).unwrap();
    fs::rename(&lock, &other).unwrap();
    write(&lock, b"replacement");
    assert_eq!(
        guard.capture(&[], LIMITS).unwrap_err(),
        CaptureError::Changed
    );
    assert_eq!(guard.verify_current(&snapshot), Err(CaptureError::Changed));
    assert_eq!(fs::read(&lock).unwrap(), b"replacement");
    assert_eq!(fs::read(&other).unwrap(), b"original");
}

#[test]
fn root_and_working_directories_must_be_protected_and_symlink_free() {
    let fixture = Fixture::new();
    mode(&fixture.parent, 0o755);
    let files = fixture.open();
    let link = fixture.parent.join("store-alias");
    symlink(&fixture.root, &link).unwrap();
    assert_eq!(
        WorkingFiles::open(&link).unwrap_err(),
        CaptureError::UnsafeFile
    );
    let link = fixture.parent.join("ancestor-alias");
    symlink(&fixture.parent, &link).unwrap();
    assert_eq!(
        WorkingFiles::open(&link.join("store")).unwrap_err(),
        CaptureError::UnsafeFile
    );
    mode(&fixture.root, 0o750);
    assert_eq!(
        WorkingFiles::open(&fixture.root).unwrap_err(),
        CaptureError::UnsafeFile
    );
    mode(&fixture.root, 0o700);

    let guard = files.try_edit().unwrap();
    let working = fixture.root.join("working");
    mode(&working, 0o750);
    assert_eq!(
        guard.capture(&[], LIMITS).unwrap_err(),
        CaptureError::UnsafeFile
    );
    fs::remove_dir(&working).unwrap();
    assert_eq!(
        guard.capture(&[], LIMITS).unwrap_err(),
        CaptureError::Missing
    );
    let other = fixture.root.join("other-working");
    directory(&other);
    symlink(&other, &working).unwrap();
    assert_eq!(
        guard.capture(&[], LIMITS).unwrap_err(),
        CaptureError::UnsafeFile
    );
}

#[test]
fn optional_enoent_is_absence_but_symlinks_special_files_and_bad_modes_fail() {
    let fixture = Fixture::new();
    directory(&fixture.path("private-dir"));
    write(&fixture.path("private-dir/source"), b"untouched");
    directory(&fixture.path("dir-leaf"));
    symlink(fixture.path("private-dir"), fixture.path("dir-link")).unwrap();
    symlink(fixture.path("missing"), fixture.path("dangling")).unwrap();
    symlink(
        fixture.path("private-dir/source"),
        fixture.path("file-link"),
    )
    .unwrap();
    mkfifoat(CWD, fixture.path("fifo"), Mode::RUSR | Mode::WUSR).unwrap();
    let _socket = bind_socket(&fixture.path("socket"));
    write(&fixture.path("mode-leaf"), b"protected value");
    mode(&fixture.path("mode-leaf"), 0o1600);
    directory(&fixture.path("mode-dir"));
    mode(&fixture.path("mode-dir"), 0o750);

    let files = fixture.open();
    let guard = files.try_edit().unwrap();
    for relative in [
        "dir-leaf",
        "dir-link/source",
        "dangling/child",
        "dangling",
        "file-link",
        "fifo",
        "socket",
        "mode-leaf",
        "mode-dir/missing",
        "private-dir/source/child",
    ] {
        let error = guard.capture(&[optional(relative)], LIMITS).unwrap_err();
        assert_eq!(error, CaptureError::UnsafeFile, "{relative}");
        assert!(!format!("{error:?} {error}").contains(relative));
    }

    for missing in ["missing", "missing-dir/leaf"] {
        let snapshot = guard.capture(&[optional(missing)], LIMITS).unwrap();
        assert_eq!(snapshot.file(Path::new(missing)), None);
        assert_eq!(
            guard.capture(&[required(missing)], LIMITS).unwrap_err(),
            CaptureError::Missing
        );
    }
    assert_eq!(
        fs::read(fixture.path("private-dir/source")).unwrap(),
        b"untouched"
    );
}

#[test]
fn root_lock_directories_and_files_require_the_effective_service_owner() {
    // The constrained container can provision a wrong owner. Non-root native
    // runs exercise the same layout through the other tests.
    if !geteuid().is_root() {
        return;
    }
    let fixture = Fixture::new();
    let files = fixture.open();
    directory(&fixture.path("child"));
    write(&fixture.path("child/leaf"), b"foreign file");
    let change_owner = |path: &Path, uid| {
        rustix::fs::chownat(CWD, path, Some(uid), None, AtFlags::empty()).unwrap();
    };
    let uid = Uid::from_raw(65_534);
    let lock = fixture.root.join("edit.lock");
    let provisioning = fixture.parent.join("service.json");
    write(&provisioning, br#"{"store_path":"store"}"#);
    change_owner(&provisioning, uid);
    assert_eq!(
        read_service_provisioning(&provisioning),
        Err(CaptureError::UnsafeFile)
    );
    change_owner(&provisioning, geteuid());
    assert!(read_service_provisioning(&provisioning).is_ok());

    change_owner(&fixture.root, uid);
    assert_eq!(
        WorkingFiles::open(&fixture.root).unwrap_err(),
        CaptureError::UnsafeFile
    );
    change_owner(&fixture.root, geteuid());
    change_owner(&lock, uid);
    assert_eq!(files.try_edit().unwrap_err(), CaptureError::UnsafeFile);
    change_owner(&lock, geteuid());

    let guard = files.try_edit().unwrap();
    for entry in ["child/leaf", "child"] {
        let path = fixture.path(entry);
        change_owner(&path, uid);
        assert_eq!(
            guard
                .capture(&[optional("child/leaf")], LIMITS)
                .unwrap_err(),
            CaptureError::UnsafeFile
        );
        change_owner(&path, geteuid());
    }
}

#[test]
fn rejects_lexical_aliases_and_duplicate_paths() {
    for relative in [
        "",
        "/",
        "/x",
        ".",
        "./x",
        "x/.",
        "x/./y",
        "x/../y",
        "../x",
        "x//y",
        "x/",
        "path\0value",
    ] {
        let error = CapturePath::new(relative, FileRequirement::Required).unwrap_err();
        assert_eq!(error, CaptureError::UnsafePath, "{relative:?}");
        assert!(!format!("{error:?} {error}").contains("path\0value"));
    }
    let fixture = Fixture::new();
    let files = fixture.open();
    let guard = files.try_edit().unwrap();
    assert_eq!(
        guard
            .capture(&[required("same"), optional("same")], LIMITS)
            .unwrap_err(),
        CaptureError::UnsafePath
    );
    let name = std::ffi::OsStr::from_bytes(b"byte-\xff");
    write(&fixture.root.join("working").join(name), b"opaque name");
    let path = CapturePath::new(name, FileRequirement::Required).unwrap();
    let snapshot = guard.capture(&[path], LIMITS).unwrap();
    assert_eq!(
        snapshot.file(Path::new(name)),
        Some(b"opaque name".as_slice())
    );
}

#[test]
fn enforces_all_limits_at_and_past_boundaries() {
    let fixture = Fixture::new();
    write(&fixture.path("a"), b"1234");
    write(&fixture.path("bb"), b"567");
    let files = fixture.open();
    let guard = files.try_edit().unwrap();
    let selected = [required("a"), required("bb"), optional("ccc")];
    let exact = CaptureLimits {
        max_paths: 3,
        max_path_bytes: 3,
        max_file_bytes: 4,
        max_total_bytes: 7,
    };
    let snapshot = guard.capture(&selected, exact).unwrap();
    guard.verify_current(&snapshot).unwrap();
    for limits in [
        CaptureLimits {
            max_paths: 2,
            ..exact
        },
        CaptureLimits {
            max_path_bytes: 2,
            ..exact
        },
        CaptureLimits {
            max_file_bytes: 3,
            ..exact
        },
        CaptureLimits {
            max_total_bytes: 6,
            ..exact
        },
    ] {
        assert_eq!(
            guard.capture(&selected, limits).unwrap_err(),
            CaptureError::Limits
        );
    }
    let zero_bytes = CaptureLimits {
        max_file_bytes: 0,
        max_total_bytes: 0,
        ..exact
    };
    write(&fixture.path("e"), b"");
    guard.capture(&[required("e")], zero_bytes).unwrap();
    assert_eq!(
        guard.capture(&[required("a")], zero_bytes).unwrap_err(),
        CaptureError::Limits
    );

    fs::rename(fixture.root.join("working"), fixture.root.join("displaced")).unwrap();
    assert_eq!(
        guard
            .capture(
                &selected,
                CaptureLimits {
                    max_paths: 2,
                    ..exact
                }
            )
            .unwrap_err(),
        CaptureError::Limits
    );
    assert_eq!(
        guard
            .capture(
                &selected,
                CaptureLimits {
                    max_path_bytes: 2,
                    ..exact
                }
            )
            .unwrap_err(),
        CaptureError::Limits
    );
}

#[test]
fn verify_current_reopens_selected_files_and_working_directory() {
    let fixture = Fixture::new();
    let file = fixture.path("a");
    write(&file, b"one");
    let files = fixture.open();
    let guard = files.try_edit().unwrap();
    let selected = [required("a"), optional("b")];
    let snapshot = guard.capture(&selected, LIMITS).unwrap();
    write(&fixture.path("unselected"), b"unselected");
    guard.verify_current(&snapshot).unwrap();

    let replacement = fixture.path("new-a");
    write(&replacement, b"one");
    fs::rename(&replacement, &file).unwrap();
    assert_eq!(guard.verify_current(&snapshot), Err(CaptureError::Changed));
    assert_eq!(fs::read(&file).unwrap(), b"one");

    let snapshot = guard.capture(&selected, LIMITS).unwrap();
    let working = fixture.root.join("working");
    fs::rename(&working, fixture.root.join("working-old")).unwrap();
    directory(&working);
    write(&file, b"two");
    assert_eq!(guard.verify_current(&snapshot), Err(CaptureError::Changed));
    assert_eq!(snapshot.file(Path::new("a")), Some(b"one".as_slice()));
    assert_eq!(fs::read(&file).unwrap(), b"two");

    let snapshot = guard.capture(&selected, LIMITS).unwrap();
    fs::remove_file(&file).unwrap();
    assert_eq!(guard.verify_current(&snapshot), Err(CaptureError::Changed));
    assert!(!file.exists());
}

#[test]
fn explicit_provisioning_and_guarded_pointer_replace_preserve_unexpected_data() {
    let fixture = Fixture::new();
    assert!(WorkingFiles::provision(&fixture.root, uuid::Uuid::nil()).is_err());
    let empty = fixture.parent.join("empty");
    directory(&empty);
    let store = WorkingFiles::provision(&empty, uuid::Uuid::nil()).unwrap();
    let guard = store.try_edit().unwrap();
    assert_eq!(guard.read_state(32).unwrap(), None);
    guard.replace_state(None, b"first", 32).unwrap();
    assert!(guard.replace_state(None, b"stale", 32).is_err());
    assert_eq!(
        guard.read_state(32).unwrap().as_deref(),
        Some(b"first".as_slice())
    );
    write(&empty.join("state.json"), b"external");
    assert!(guard.replace_state(Some(&[1; 32]), b"lost", 32).is_err());
    assert_eq!(fs::read(empty.join("state.json")).unwrap(), b"external");
}

#[test]
fn complete_inventory_counts_directories_and_full_relative_paths() {
    use inventory::CatalogEntry;

    let fixture = Fixture::new();
    let leaf = "ports/radio.json";
    directory(&fixture.path("ports"));
    write(&fixture.path(leaf), b"{}");
    let store = fixture.open();
    let guard = store.try_edit().unwrap();
    let catalog = |path: &Path| match path.to_str()? {
        "ports" => Some(CatalogEntry::Directory),
        "ports/radio.json" => Some(CatalogEntry::File),
        _ => None,
    };
    let exact = CaptureLimits {
        max_paths: 2,
        max_path_bytes: leaf.len(),
        ..LIMITS
    };
    for bounds in [
        CaptureLimits {
            max_paths: 1,
            ..exact
        },
        CaptureLimits {
            max_path_bytes: leaf.len() - 1,
            ..exact
        },
    ] {
        assert_eq!(
            guard.inventory(bounds, catalog).unwrap_err(),
            CaptureError::Limits
        );
    }
    let snapshot = guard.inventory(exact, catalog).unwrap();
    assert_eq!(snapshot.directories().unwrap(), &[PathBuf::from("ports")]);
    assert_eq!(snapshot.file(Path::new(leaf)), Some(b"{}".as_slice()));
}

#[test]
fn inventory_retries_when_files_or_directories_appear_during_discovery() {
    use super::inventory::CatalogEntry;
    use std::cell::Cell;

    for (added, role) in [
        ("ports/new.json", CatalogEntry::File),
        ("ports/new", CatalogEntry::Directory),
    ] {
        let fixture = Fixture::new();
        directory(&fixture.path("ports"));
        write(&fixture.path("ports/current.json"), b"saved");
        let store = fixture.open();
        let guard = store.try_edit().unwrap();
        let walks = Cell::new(0);
        let catalog = |path: &Path| {
            if path == Path::new("ports") {
                walks.set(walks.get() + 1);
                if walks.get() == 2 {
                    // An external edit lands after the first capture, before the
                    // second walk opens this directory.
                    match role {
                        CatalogEntry::File => write(&fixture.path(added), b"new"),
                        CatalogEntry::Directory => directory(&fixture.path(added)),
                    }
                }
                Some(CatalogEntry::Directory)
            } else if path == Path::new("ports/current.json") {
                Some(CatalogEntry::File)
            } else {
                (path == Path::new(added)).then_some(role)
            }
        };
        assert_eq!(
            guard.inventory(LIMITS, catalog).unwrap_err(),
            CaptureError::Changed
        );
        let snapshot = guard.inventory(LIMITS, catalog).unwrap();
        assert_eq!(
            snapshot.file(Path::new("ports/current.json")),
            Some(b"saved".as_slice())
        );
        match role {
            CatalogEntry::File => {
                assert_eq!(snapshot.file(Path::new(added)), Some(b"new".as_slice()))
            }
            CatalogEntry::Directory => {
                assert!(
                    snapshot
                        .directories()
                        .unwrap()
                        .iter()
                        .any(|path| path == Path::new(added))
                );
            }
        }
    }
}

#[test]
fn immutable_inventory_and_removal_respect_caller_bounds() {
    use super::immutable::{ArtifactLimits, InstallError, maintenance::ArtifactPath};

    let fixture = Fixture::new();
    for namespace in ["objects", "manifests", "journals", "private"] {
        directory(&fixture.root.join(namespace));
    }
    let store = fixture.open();
    let lease = store.try_writer_lease().unwrap();
    let guard = store.try_edit().unwrap();
    let bounds = CaptureLimits {
        max_paths: 7,
        max_path_bytes: 128,
        ..LIMITS
    };
    let artifact_bounds = ArtifactLimits {
        max_path_bytes: bounds.max_path_bytes,
        max_file_bytes: bounds.max_file_bytes,
    };
    let shard = "objects/00000000-0000-0000-0000-000000000123";
    let object = format!("{shard}/version-1.json");
    let manifest = "manifests/current.json";
    let provisioned = b"{\"name\":\"retired-profile\"}";
    guard
        .install_public_copy(&object, provisioned, artifact_bounds)
        .unwrap();
    guard
        .install_public_copy(manifest, b"{\"objects\":[]}", artifact_bounds)
        .unwrap();
    let opaque_name = std::ffi::OsStr::from_bytes(b"notes-\xff");
    let notes = [
        fixture.root.join("manifests").join(opaque_name),
        fixture.root.join(shard).join(opaque_name),
        fixture.root.join(shard).join("README.txt"),
        fixture
            .root
            .join("manifests/retained-notes-before-offline-maintenance-snapshot-rotation.txt"),
    ];
    for note in &notes {
        write(note, b"operator notes");
    }

    let expected = [manifest.to_owned(), object.clone()];
    assert_eq!(guard.discover_artifacts(bounds).unwrap(), expected);
    // Every unregistered entry counts toward the inventory budget.
    for limited in [
        CaptureLimits {
            max_paths: 2,
            ..bounds
        },
        CaptureLimits {
            max_paths: 6,
            ..bounds
        },
        CaptureLimits {
            max_path_bytes: shard.len(),
            ..bounds
        },
        CaptureLimits {
            max_path_bytes: object.len(),
            ..bounds
        },
    ] {
        assert!(matches!(
            guard.discover_artifacts(limited),
            Err(CaptureError::Limits)
        ));
    }

    let captured = guard
        .capture_artifact(ArtifactPath::parse(&object).unwrap(), artifact_bounds)
        .unwrap();
    assert_eq!(captured.bytes(), provisioned);
    assert_eq!(captured.path().relative(), object);
    let short = ArtifactLimits {
        max_path_bytes: object.len() - 1,
        ..artifact_bounds
    };
    assert_eq!(
        guard.check_artifact_copy(&object, provisioned, short),
        Err(InstallError::Store(CaptureError::Limits))
    );
    let archived = b"{\"name\":\"previous-profile\"}";
    assert_eq!(
        guard.check_artifact_copy(&object, archived, artifact_bounds),
        Err(InstallError::Conflict)
    );
    assert_eq!(
        guard.remove_artifact_checked(
            &lease,
            &object,
            &super::immutable::artifact_sha256(archived),
            artifact_bounds,
            || panic!("stale digest reached the removal recheck"),
        ),
        Err(InstallError::Conflict)
    );
    assert_eq!(fs::read(fixture.root.join(&object)).unwrap(), provisioned);
    assert!(matches!(
        guard.remove_artifact_checked(&lease, &object, captured.sha256(), short, || panic!(
            "over-budget removal must stop before rechecking the selection"
        ),),
        Err(InstallError::Limits)
    ));
    let object_path = fixture.root.join(&object);
    fs::set_permissions(&object_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        guard.remove_artifact_checked(&lease, &object, captured.sha256(), artifact_bounds, || {
            panic!("unprotected immutable file reached the removal recheck")
        }),
        Err(InstallError::Store(CaptureError::UnsafeFile))
    );
    assert_eq!(fs::read(&object_path).unwrap(), provisioned);
    fs::set_permissions(&object_path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(guard.discover_artifacts(bounds).unwrap(), expected);
    guard
        .remove_artifact_checked(&lease, &object, captured.sha256(), artifact_bounds, || {
            Ok(())
        })
        .unwrap();
    assert_eq!(
        guard.discover_artifacts(bounds).unwrap(),
        [manifest.to_owned()]
    );
    for note in notes {
        assert_eq!(fs::read(note).unwrap(), b"operator notes");
    }
}

#[test]
fn public_artifact_recovery_refuses_a_blocked_shard_and_private_targets() {
    use super::immutable::{ArtifactLimits, InstallError, maintenance::ArtifactPath};

    let fixture = Fixture::new();
    for namespace in ["objects", "manifests", "journals", "private"] {
        directory(&fixture.root.join(namespace));
    }
    let store = fixture.open();
    let guard = store.try_edit().unwrap();
    let id = uuid::Uuid::nil();
    let shard = fixture.root.join("objects").join(id.to_string());
    let public = format!("objects/{id}/retained.json");
    let sealed = format!("private/{id}/{id}.sealed.json");
    let limits = ArtifactLimits {
        max_path_bytes: 128,
        max_file_bytes: 64,
    };
    let discovery = CaptureLimits {
        max_path_bytes: limits.max_path_bytes,
        ..LIMITS
    };
    assert!(ArtifactPath::parse("notes/archive.txt").is_none());
    assert_eq!(
        guard.install_public_copy(&sealed, b"public bytes", limits),
        Err(InstallError::InvalidTarget)
    );
    assert!(
        fs::read_dir(fixture.root.join("private"))
            .unwrap()
            .next()
            .is_none()
    );

    write(&shard, b"retained operator notes");
    assert_eq!(
        guard.discover_artifacts(discovery),
        Err(CaptureError::UnsafeFile)
    );
    assert_eq!(
        guard.install_public_copy(&public, b"public bytes", limits),
        Err(InstallError::Store(CaptureError::UnsafeFile))
    );
    assert_eq!(fs::read(&shard).unwrap(), b"retained operator notes");
    let notes = fixture.parent.join("archive-notes");
    fs::rename(shard, &notes).unwrap();
    guard
        .install_public_copy(&public, b"public bytes", limits)
        .unwrap();
    assert_eq!(guard.discover_artifacts(discovery).unwrap(), [public]);
    assert_eq!(fs::read(notes).unwrap(), b"retained operator notes");
}

#[test]
fn manual_permanent_links_require_expected_record_and_store_writer() {
    use super::immutable::artifact_sha256;

    let fixture = Fixture::new();
    let store = fixture.open();
    let lease = store.try_writer_lease().unwrap();
    let guard = store.try_edit().unwrap();

    let another_fixture = Fixture::new();
    let another = another_fixture.open();
    let wrong_lease = another.try_writer_lease().unwrap();
    let initial = b"{\"version\":1,\"ports\":{}}";
    let changed = b"{\"version\":1,\"ports\":{\"local\":{\"2000\":\"monitor\"}}}";

    assert!(guard.read_permanent_links(128).unwrap().is_none());
    assert!(
        guard
            .replace_permanent_links(&wrong_lease, None, initial, 128)
            .is_err()
    );
    guard
        .replace_permanent_links(&lease, None, initial, 128)
        .unwrap();
    assert!(
        guard
            .replace_permanent_links(&lease, None, changed, 128)
            .is_err()
    );
    let expected = artifact_sha256(initial);
    guard
        .replace_permanent_links(&lease, Some(&expected), changed, 128)
        .unwrap();
    drop(guard);
    let reopened = fixture.open();
    assert_eq!(
        reopened
            .try_edit()
            .unwrap()
            .read_permanent_links(128)
            .unwrap(),
        Some(changed.to_vec())
    );
}

#[test]
fn partial_voice_write_restores_the_committed_prefix_before_retry() {
    use super::{
        immutable::InstallError,
        transaction::{STAGED_VOICE_MODEL, VOICE_DIRECTORY, VOICE_MODEL, new_identity},
    };

    // File-size limits and SIGXFSZ disposition are process-wide.
    const CHILD: &str = "RPTADV_TEST_PARTIAL_VOICE_WRITE";
    let Some(mode) = env::var_os(CHILD) else {
        for mode in ["restored", "unconfirmed"] {
            let output = std::process::Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "working_files::tests::partial_voice_write_restores_the_committed_prefix_before_retry",
                ])
                .env(CHILD, mode)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{mode}: {stdout}"
            );
        }
        return;
    };
    let unconfirmed = mode.as_encoded_bytes() == b"unconfirmed";
    let fixture = Fixture::new();
    let store = fixture.open();
    let writer = store.try_writer_lease().unwrap();
    let guard = store.try_edit().unwrap();
    let id = new_identity().unwrap();
    guard.create_voice(&writer, id, b"name", b"config").unwrap();
    assert!(!guard.append_voice(&writer, id, 0, 6, b"abc").unwrap());
    let dir = fixture.root.join(VOICE_DIRECTORY).join(id.to_string());
    let staged = dir.join(STAGED_VOICE_MODEL);

    let mut original = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: these process-local calls run in the isolated child. Both limits are live.
    let (result, restored) = unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut original), 0);
        let limited = libc::rlimit {
            rlim_cur: if unconfirmed { 2 } else { 4 },
            rlim_max: original.rlim_max,
        };
        let prior = libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        assert_ne!(prior, libc::SIG_ERR);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limited), 0);
        let result = guard.append_voice_with(&writer, id, 3, 6, b"def", || {
            if unconfirmed {
                fs::OpenOptions::new()
                    .write(true)
                    .open(&staged)
                    .unwrap()
                    .set_len(0)
                    .unwrap();
            }
        });
        let restored = libc::setrlimit(libc::RLIMIT_FSIZE, &original);
        assert_ne!(libc::signal(libc::SIGXFSZ, prior), libc::SIG_ERR);
        (result, restored)
    };
    assert_eq!(restored, 0);
    let (prefix, retry, expected_error) = if unconfirmed {
        (&b""[..], &b"abcdef"[..], InstallError::DurabilityUnknown)
    } else {
        (&b"abc"[..], &b"def"[..], InstallError::Io)
    };
    assert_eq!(result, Err(expected_error));
    assert_eq!(fs::read(staged).unwrap(), prefix);
    let draft = guard.voice_upload(id, 128).unwrap().unwrap();
    assert_eq!((draft.offset, draft.ready), (prefix.len() as u64, false));
    assert!(
        guard
            .append_voice(&writer, id, draft.offset, 6, retry)
            .unwrap()
    );
    let held = guard.open_voice_draft(&writer, id, 6).unwrap();
    guard.commit_voice(&writer, held).unwrap();
    assert_eq!(fs::read(dir.join(VOICE_MODEL)).unwrap(), b"abcdef");
}

#[test]
fn voice_model_append_is_guarded_and_publishes_only_the_complete_pair() {
    use super::{immutable::InstallError, transaction::new_identity};
    let f = Fixture::new();
    let foreign = Fixture::new();
    let files = f.open();
    let lease = files.try_writer_lease().unwrap();
    let foreign_store = foreign.open();
    let foreign_lease = foreign_store.try_writer_lease().unwrap();
    let guard = files.try_edit().unwrap();
    let id = new_identity().unwrap();
    assert!(guard.voice_uploads(128).unwrap().is_empty());
    assert!(
        guard
            .create_voice(&foreign_lease, id, b"name", b"config")
            .is_err()
    );
    guard.create_voice(&lease, id, b"name", b"config").unwrap();
    let model = f
        .root
        .join("speech-voices")
        .join(id.to_string())
        .join("voice.onnx");
    assert!(!model.exists());
    let draft = guard.voice_upload(id, 128).unwrap().unwrap();
    assert_eq!(
        (&draft.metadata[..], draft.offset, draft.ready),
        (&b"name"[..], 0, false)
    );
    assert_eq!(
        guard.append_voice(&lease, id, 1, 6, b"abc"),
        Err(InstallError::Conflict)
    );
    assert!(!guard.append_voice(&lease, id, 0, 6, b"abc").unwrap());
    assert!(!model.exists());
    assert!(guard.append_voice(&lease, id, 3, 6, b"def").unwrap());
    assert!(!model.exists());
    assert!(!guard.voice_upload(id, 128).unwrap().unwrap().ready);
    assert!(guard.append_voice(&lease, id, 6, 6, &[]).unwrap());
    assert!(guard.open_voice_draft(&foreign_lease, id, 6).is_err());
    let held = guard.open_voice_draft(&lease, id, 6).unwrap();
    assert!(guard.commit_voice(&foreign_lease, held).is_err());
    let held = guard.open_voice_draft(&lease, id, 6).unwrap();
    let other = foreign_store.try_edit().unwrap();
    assert_eq!(
        other.commit_voice(&foreign_lease, held),
        Err(InstallError::Conflict)
    );
    let held = guard.open_voice_draft(&lease, id, 6).unwrap();
    drop(guard);
    for (file, expected) in [(held.model(), b"abcdef"), (held.config(), b"config")] {
        use std::os::unix::fs::FileExt;
        let mut bytes = [0; 6];
        file.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(&bytes, expected);
        let denied = file.write_at(b"x", 0).unwrap_err();
        assert_eq!(denied.raw_os_error(), Some(libc::EBADF));
    }
    assert_eq!(held.config().metadata().unwrap().nlink(), 2);
    let guard = files.try_edit().unwrap();
    guard.commit_voice(&lease, held).unwrap();
    let config = fs::metadata(model.with_extension("onnx.json")).unwrap();
    assert_eq!(config.nlink(), 1);
    let ready = guard.voice_upload(id, 128).unwrap().unwrap();
    assert_eq!((ready.offset, ready.ready), (6, true));
    assert_eq!(std::fs::read(&model).unwrap(), b"abcdef");
    assert_eq!(
        std::fs::read(model.with_extension("onnx.json")).unwrap(),
        b"config"
    );
    assert!(guard.remove_voice(&foreign_lease, id).is_err());
    guard.remove_voice(&lease, id).unwrap();
    assert!(!model.exists());
    assert!(guard.voice_uploads(128).unwrap().is_empty());
}

#[test]
fn voice_draft_requires_the_exact_protected_config_pair_and_model() {
    use super::{
        immutable::InstallError,
        transaction::{STAGED_VOICE_MODEL, VOICE_DIRECTORY, new_identity},
    };

    let f = Fixture::new();
    let store = f.open();
    let lease = store.try_writer_lease().unwrap();
    let guard = store.try_edit().unwrap();
    let id = new_identity().unwrap();
    guard.create_voice(&lease, id, b"name", b"config").unwrap();
    assert!(matches!(
        guard.open_voice_draft(&lease, id, 0),
        Err(InstallError::Conflict)
    ));
    assert!(guard.append_voice(&lease, id, 0, 6, b"abcdef").unwrap());
    let dir = f.root.join(VOICE_DIRECTORY).join(id.to_string());
    let part = dir.join("voice.part.onnx.json");
    let model = dir.join(STAGED_VOICE_MODEL);
    let alias = dir.join("extra");
    for leaf in [&model, &part] {
        let held = guard.open_voice_draft(&lease, id, 6).unwrap();
        mode(leaf, 0o640);
        assert_eq!(
            guard.commit_voice(&lease, held),
            Err(InstallError::Store(CaptureError::UnsafeFile))
        );
        assert!(matches!(
            guard.open_voice_draft(&lease, id, 6),
            Err(InstallError::Store(CaptureError::UnsafeFile))
        ));
        mode(leaf, 0o600);
        fs::hard_link(leaf, &alias).unwrap();
        assert!(matches!(
            guard.open_voice_draft(&lease, id, 6),
            Err(InstallError::Store(CaptureError::UnsafeFile))
        ));
        fs::remove_file(&alias).unwrap();
    }
    // Both protected names still have two links, but no longer name the same file.
    fs::rename(&part, &alias).unwrap();
    write(&part, b"config");
    fs::hard_link(&part, dir.join("second")).unwrap();
    assert!(matches!(
        guard.open_voice_draft(&lease, id, 6),
        Err(InstallError::Store(CaptureError::Changed))
    ));
}

#[test]
fn voice_draft_rejects_substitution_and_in_place_changes_during_validation() {
    use super::{
        immutable::InstallError,
        transaction::{STAGED_VOICE_MODEL, VOICE_DIRECTORY, VOICE_MODEL, new_identity},
    };

    let f = Fixture::new();
    let store = f.open();
    let lease = store.try_writer_lease().unwrap();
    for leaf in [
        STAGED_VOICE_MODEL,
        "voice.part.onnx.json",
        "upload.json",
        "directory",
        "removed",
    ] {
        let id = new_identity().unwrap();
        let dir = f.root.join(VOICE_DIRECTORY).join(id.to_string());
        let guard = store.try_edit().unwrap();
        guard.create_voice(&lease, id, b"name", b"config").unwrap();
        assert!(guard.append_voice(&lease, id, 0, 6, b"abcdef").unwrap());
        let draft = guard.open_voice_draft(&lease, id, 6).unwrap();
        drop(guard);

        let path = dir.join(leaf);
        match leaf {
            "removed" => fs::remove_file(dir.join(STAGED_VOICE_MODEL)).unwrap(),
            "directory" => {
                fs::rename(&dir, dir.with_extension("old")).unwrap();
                directory(&dir);
            }
            "voice.part.onnx.json" => {
                // Same inode and length, including the second hardlink. Force a
                // distinct timestamp even on a filesystem with coarse resolution.
                write(&path, b"change");
                File::open(&path)
                    .unwrap()
                    .set_modified(std::time::SystemTime::UNIX_EPOCH)
                    .unwrap();
            }
            _ => {
                let bytes = fs::read(&path).unwrap();
                fs::remove_file(&path).unwrap();
                write(&path, &bytes);
            }
        }
        let guard = store.try_edit().unwrap();
        assert_eq!(
            guard.commit_voice(&lease, draft),
            Err(InstallError::Conflict)
        );
        assert!(!dir.join(VOICE_MODEL).exists());
    }
}

#[test]
fn voice_draft_recovers_its_prefix_and_hides_an_interrupted_initializer() {
    use super::{
        immutable::InstallError,
        transaction::{STAGED_VOICE_MODEL, VOICE_DIRECTORY, VOICE_MODEL, new_identity},
    };

    let fixture = Fixture::new();
    let id = new_identity().unwrap();
    let interrupted_id = new_identity().unwrap();
    let voice_root = fixture.root.join(VOICE_DIRECTORY);
    let draft_dir = voice_root.join(id.to_string());
    let interrupted = voice_root.join(interrupted_id.to_string());
    let model = draft_dir.join(VOICE_MODEL);
    let config = b"{\"sample_rate\":22050}";
    {
        let store = fixture.open();
        let lease = store.try_writer_lease().unwrap();
        let guard = store.try_edit().unwrap();
        write(&voice_root, b"unexpected file");
        assert!(matches!(
            guard.voice_upload(id, 128),
            Err(CaptureError::UnsafeFile)
        ));
        assert!(matches!(
            guard.voice_uploads(128),
            Err(CaptureError::UnsafeFile)
        ));
        fs::remove_file(&voice_root).unwrap();
        guard
            .create_voice(&lease, id, b"voice metadata", config)
            .unwrap();
        assert!(!guard.append_voice(&lease, id, 0, 6, b"abc").unwrap());

        // Initialization writes files before publishing the upload metadata.
        directory(&interrupted);
        write(&interrupted.join(STAGED_VOICE_MODEL), b"");
        write(&interrupted.join("voice.onnx.json"), config);
    }

    let store = fixture.open();
    let lease = store.try_writer_lease().unwrap();
    let guard = store.try_edit().unwrap();
    let uploads = guard.voice_uploads(128).unwrap();
    let [draft] = uploads.as_slice() else {
        panic!("expected one registered draft after reopening");
    };
    assert_eq!((draft.id, draft.offset, draft.ready), (id, 3, false));
    assert_eq!(draft.metadata, b"voice metadata");
    assert!(guard.voice_upload(interrupted_id, 128).unwrap().is_none());
    directory(&model);
    assert!(matches!(
        guard.voice_upload(id, 128),
        Err(CaptureError::UnsafeFile)
    ));
    fs::remove_dir(&model).unwrap();
    assert_eq!(
        guard.create_voice(&lease, id, b"different metadata", b"{}"),
        Err(InstallError::Conflict)
    );
    assert_eq!(
        guard.append_voice(&lease, id, draft.offset, 6, b""),
        Err(InstallError::Conflict)
    );
    assert_eq!(
        guard.append_voice(&lease, id, 0, 0, &[]),
        Err(InstallError::Conflict)
    );
    assert!(matches!(
        guard.open_voice_draft(&lease, id, 6),
        Err(InstallError::Conflict)
    ));
    assert!(!model.exists());
    assert_eq!(
        fs::read(draft_dir.join(STAGED_VOICE_MODEL)).unwrap(),
        b"abc"
    );

    assert!(
        guard
            .append_voice(&lease, id, draft.offset, 6, b"def")
            .unwrap()
    );
    let held = guard.open_voice_draft(&lease, id, 6).unwrap();
    guard.commit_voice(&lease, held).unwrap();
    assert_eq!(fs::read(&model).unwrap(), b"abcdef");
    assert_eq!(fs::read(model.with_extension("onnx.json")).unwrap(), config);
    assert_eq!(fs::read(interrupted.join(STAGED_VOICE_MODEL)).unwrap(), b"");

    // A stale directory at the draft path prevents cleanup after withdrawal.
    directory(&draft_dir.join(STAGED_VOICE_MODEL));
    assert_eq!(
        guard.remove_voice(&lease, id),
        Err(InstallError::DurabilityUnknown)
    );
    assert!(guard.voice_upload(id, 128).unwrap().is_none());
    assert!(guard.voice_uploads(128).unwrap().is_empty());
    assert!(voice_root.join(format!(".removed-{id}")).is_dir());
}

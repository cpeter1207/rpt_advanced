//! Untrusted HAL input can never choose a command, unit, mount flag or arbitrary path.
use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn only_typed_provider_fields_reach_workers() {
    for data in [
        json!({"kind":"local"}),
        json!({"kind":"nfs","server":"files.example","path":"/rpt/data"}),
        json!({"kind":"nfs","server":"192.0.2.10","path":"/"}),
        json!({"kind":"smb","server":"files","share":"rpt","profile":"site-2"}),
        json!({"kind":"onedrive","profile":"RPT","path":"storage/site_1"}),
        json!({"kind":"dropbox","profile":"staff"}),
        json!({"kind":"google_drive","profile":"station","path":""}),
    ] {
        assert_eq!(validate(&data), Ok(()), "{data}");
    }
    for data in [
        json!({}),
        json!({"kind":"local","path":"/"}),
        json!({"kind":"nfs","server":"files","path":"relative"}),
        json!({"kind":"nfs","server":"bad%host","path":"/"}),
        json!({"kind":"smb","server":"bad host","share":"site","profile":"backup"}),
        json!({"kind":"smb","server":"storage","share":"a".repeat(129),"profile":"backup"}),
        json!({"kind":"nfs","server":"files..net","path":"/share"}),
        json!({"kind":"nfs","server":"-files","path":"/share"}),
        json!({"kind":"nfs","server":"files-","path":"/share"}),
        json!({"kind":"nfs","server":"n".repeat(64),"path":"/share"}),
        json!({"kind":"nfs","server":"a.".repeat(150),"path":"/share"}),
        json!({"kind":"nfs","server":"files","path":"/share/../test"}),
        json!({"kind":"nfs","server":"files","path":"/a,b"}),
        json!({"kind":"smb","server":"files","share":"share/root","profile":"site"}),
        json!({"kind":"smb","server":"files","share":"site","profile":"../file"}),
        json!({"kind":"smb","server":"files","share":"site","profile":"-name"}),
        json!({"kind":"smb","server":"files","share":"site","profile":"x","password":"forbidden"}),
        json!({"kind":"onedrive","profile":"RPT","path":"/test"}),
        json!({"kind":"dropbox","profile":"RPT","path":"data//bad"}),
        json!({"kind":"dropbox","profile":"RPT","path":"data/."}),
        json!({"kind":"dropbox","profile":"RPT","path":"data/%i"}),
        json!({"kind":"dropbox","profile":"RPT","path":"abc".repeat(200)}),
        json!({"kind":"google_drive","profile":"RPT\nExecStart=bad"}),
    ] {
        assert_eq!(validate(&data), Err("invalid_destination"), "{data}");
    }
}

struct Fixture(Host);
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0.root).unwrap();
    }
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        let host = Host { root };
        for path in [
            crate::JOB_ROOT,
            "/proc/self",
            "/proc/sys/kernel/random",
            "/run/systemd/system",
            "/usr/bin",
            MOUNT,
        ] {
            fs::create_dir_all(host.path(path)).unwrap();
        }
        fs::write(
            host.path("/proc/sys/kernel/random/boot_id"),
            Uuid::new_v4().to_string(),
        )
        .unwrap();
        fs::write(host.path("/proc/self/mountinfo"), "").unwrap();
        let point = host.path(MOUNT);
        let f = std::fs::File::open(&point).unwrap();
        use std::os::fd::AsRawFd;
        let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", f.as_raw_fd())).unwrap();
        let id = info
            .lines()
            .find_map(|l| l.strip_prefix("mnt_id:"))
            .unwrap()
            .trim();
        fs::write(host.path("id"), id).unwrap();
        let local = host.path(crate::JOB_ROOT).join("backups");
        std::os::unix::fs::symlink(&point, local).unwrap();
        let result = Self(host);
        result.program("systemctl",r#"
set -eu
info=proc/self/mountinfo
case "$1" in
    daemon-reload) exit 0 ;;
    stop) test ! -f busy || exit 1; : >"$info"; exit 0 ;;
    start) unit=run/systemd/system/$2 ;;
esac
test ! -e fail || exit 1
source=$(sed -n 's/^What=//p' "$unit")
kind=$(sed -n 's/^Type=//p' "$unit")
if [ "$kind" != notify ]; then
    grep -qx 'DirectoryMode=0000' "$unit"
    grep -qx 'ReadWriteOnly=yes' "$unit"
fi
case "$kind" in
  notify) source=$(sed -n 's/^ExecStart=.* --devname \([^ ]*\).*/\1/p' "$unit"); kind=fuse.rclone ;;
  none) source=/dev/sda; kind=ext4 ;;
esac
if [ -e bad-target ] && [ "$kind" = nfs ]; then exit 1; fi
printf '%s 1 0:3 / /mnt/rpt-advanced-backups rw,nosuid,nodev,noexec - %s %s rw\n' "$(cat id)" "$kind" "$source" >"$info"
"#);
        result.program(
            "fusermount3",
            "test ! -e busy || exit 1; : >proc/self/mountinfo",
        );
        result.program("rclone",r#"
test ! -e offline || exit 1
test ! -e missing || exit 4
if [ -f delayed ]; then rm delayed; exit 1; fi
if [ -e corrupt ]; then printf 'oops'; else
    for file do case "$file" in staff:*) file=${file#staff:}; cat "mnt/rpt-advanced-backups/${file##*/}" ;; esac; done
fi"#);
        result
    }
    fn program(&self, name: &str, body: &str) {
        let path = self.0.path(&format!("/usr/bin/{name}"));
        fs::write(
            &path,
            format!(
                "#!/bin/sh\ncd '{}' || exit 1\n{body}\n",
                self.0.root.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fn profile(&self, provider: &str) -> std::path::PathBuf {
        let dir = self
            .0
            .path("/etc/rpt-advanced-management/profiles")
            .join(provider);
        fs::create_dir_all(&dir).unwrap();
        let profile = dir.join("staff.conf");
        fs::write(&profile, "private-value").unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
        profile
    }
}

#[test]
fn a_switch_binds_the_approved_profile_and_keeps_the_previous_destination_on_failure() {
    let fixture = Fixture::new();
    let h = &fixture.0;
    let local = json!({"kind":"local"});
    let smb = json!({"kind":"smb","profile":"staff","server":"storage","share":"site"});
    let nfs = json!({"kind":"nfs","server":"nas","path":"/backup"});
    let cloud = json!({"kind":"dropbox","profile":"staff","path":"one"});
    assert_eq!(h.status().unwrap()["configuration"], local);
    assert_eq!(h.status().unwrap()["status"]["ready"], false);
    let original = h.change(None).unwrap();
    assert_eq!(original["status"]["ready"], true);
    assert_eq!(h.change(Some(&smb)), Err("profile_unavailable"));
    assert_eq!(h.change(Some(&cloud)), Err("profile_unavailable"));
    let creds = fixture.profile("smb");
    let binding = creds.with_extension("json");
    fs::write(&binding, br#"{"server":"wrong","share":"site"}"#).unwrap();
    assert_eq!(h.change(Some(&smb)), Err("profile_unavailable"));
    fs::write(&binding, br#"{"server":"storage","share":"site"}"#).unwrap();
    let active = h.change(Some(&smb)).unwrap();
    assert_eq!(active["configuration"], smb);
    assert_ne!(
        active["status"]["destination_id"],
        original["status"]["destination_id"]
    );
    assert!(!active.to_string().contains("private-value"));
    assert_eq!(
        active["status"]["profiles"],
        json!([{"kind":"smb","profile":"staff"}])
    );
    fs::write(h.path("busy"), "").unwrap();
    assert_eq!(h.change(Some(&local)), Err("busy"));
    assert_eq!(h.status().unwrap()["configuration"], smb);
    fs::remove_file(h.path("busy")).unwrap();
    fs::write(h.path("bad-target"), "").unwrap();
    assert!(h.change(Some(&nfs)).is_err());
    assert_eq!(h.status().unwrap()["configuration"], smb);
    assert_eq!(h.status().unwrap()["status"]["ready"], true);
    fs::remove_file(h.path("bad-target")).unwrap();
    assert_eq!(h.change(Some(&nfs)).unwrap()["configuration"], nfs);
    fixture.profile("dropbox");
    assert_eq!(h.change(Some(&cloud)).unwrap()["configuration"], cloud);
    assert_eq!(
        h.change(Some(&local)).unwrap()["status"]["destination_id"],
        original["status"]["destination_id"]
    );
}

#[test]
fn publication_requires_shared_mount_lease_no_replace_and_verified_data() {
    let fixture = Fixture::new();
    let h = &fixture.0;
    assert!(h.acquire().is_err());
    let active = h.change(None).unwrap();
    let lease = h.acquire().unwrap();
    let second = h.acquire().unwrap();
    assert_eq!(active["status"]["destination_id"], lease.id().to_string());
    assert_eq!(h.change(Some(&json!({"kind":"local"}))), Err("busy"));
    let id = Uuid::new_v4();
    let data = format!("{id}.rpt");
    let record = format!("{id}.json");
    for name in [
        "../etc/passwd",
        "metadata.json",
        "../../untrusted.rpt",
        &format!("{id}.other"),
    ] {
        assert_eq!(lease.publish(name, b"x"), Err("invalid_backup"));
        assert_eq!(lease.read(name, 10), Err("invalid_backup"));
    }
    assert_eq!(lease.read(&data, 8), Err("invalid_backup"));
    assert_eq!(h.status().unwrap()["status"]["ready"], true);
    lease.publish(&data, b"sealed").unwrap();
    assert_eq!(lease.records(), Ok(vec![]));
    let up = "11111111-22AA-4BBB-9AAA-000000000000";
    fs::write(h.path(MOUNT).join("bad.json"), "").unwrap();
    fs::write(h.path(MOUNT).join(format!("{up}.json")), "").unwrap();
    assert_eq!(
        lease.publish(&format!("{up}.rpt"), b"bad"),
        Err("invalid_backup")
    );
    assert!(lease.publish(&data, b"replacement").is_err());
    assert_eq!(lease.read(&data, 5), Err("invalid_backup"));
    assert_eq!(lease.read(&data, 6), Ok(b"sealed".to_vec()));
    lease.publish(&record, b"done").unwrap();
    let link = format!("{}.json", Uuid::new_v4());
    std::os::unix::fs::symlink(&record, h.path(MOUNT).join(&link)).unwrap();
    assert!(lease.read(&link, 32).is_err());
    assert_eq!(second.records(), Ok(vec![id]));
    fs::write(h.path("/proc/self/mountinfo"), "").unwrap();
    assert_eq!(lease.records(), Err(OFFLINE));
    assert_eq!(
        lease.publish(&format!("{}.rpt", Uuid::new_v4()), b"new"),
        Err(OFFLINE)
    );
    assert!(h.acquire().is_err());
    assert_eq!(h.status().unwrap()["status"]["ready"], false);
    drop(lease);
    drop(second);
    let local = test_lease(&h.path(MOUNT), id);
    assert_eq!(local.read(&record, 128).unwrap(), b"done");
}

#[test]
fn completion_and_archive_are_both_confirmed_on_cloud_backend() {
    let fixture = Fixture::new();
    let h = &fixture.0;
    fixture.profile("onedrive");
    let cloud = json!({"kind":"onedrive","profile":"staff"});
    assert_eq!(
        id(&cloud).unwrap(),
        id(&json!({"kind":"onedrive","profile":"staff","path":""})).unwrap()
    );
    assert_eq!(h.change(Some(&cloud)).unwrap()["configuration"], cloud);
    let lease = h.acquire().unwrap();
    let id = Uuid::new_v4();
    let data = format!("{id}.rpt");
    let record = format!("{id}.json");
    lease.publish(&data, b"sealed").unwrap();
    assert!(lease.read(&data, 1).is_err());
    fs::write(h.path("missing"), "").unwrap();
    assert_eq!(lease.read(&record, 8), Err("invalid_backup"));
    assert_eq!(h.status().unwrap()["status"]["ready"], true);
    fs::remove_file(h.path("missing")).unwrap();
    fs::write(h.path("corrupt"), "").unwrap();
    assert_eq!(lease.publish(&record, b"done"), Err("verification_failed"));
    fs::write(h.path("offline"), "").unwrap();
    assert_eq!(lease.read(&data, 8), Err(OFFLINE));
    assert_eq!(h.status().unwrap()["status"]["ready"], false);
    fs::remove_file(h.path("offline")).unwrap();
    fs::remove_file(h.path("corrupt")).unwrap();
    assert_eq!(lease.read(&data, 8).unwrap(), b"sealed");
    assert_eq!(h.status().unwrap()["status"]["ready"], true);
    drop(lease);
    fs::write(h.path("busy"), "").unwrap();
    assert_eq!(h.change(Some(&json!({"kind":"local"}))), Err(BUSY));
}

#[test]
fn an_interrupted_switch_cannot_admit_jobs_or_be_replaced_until_reconciled() {
    let fixture = Fixture::new();
    let h = &fixture.0;
    let next = json!({"kind":"nfs","server":"server","path":"/share"});
    let selected = h.change(None).unwrap();
    let mut s = h.selection().unwrap();
    s.pending = Some(next.clone());
    h.commit(&s).unwrap();
    assert_eq!(h.status().unwrap()["status"]["pending"], true);
    assert_eq!(h.status().unwrap()["status"]["ready"], false);
    assert_eq!(h.change(Some(&next)), Err(BUSY));
    assert!(h.acquire().is_err());
    h.start(&Target::parse(&next).unwrap()).unwrap();
    let restored = h.change(None).unwrap();
    assert_eq!(restored["configuration"], selected["configuration"]);
    assert_eq!(restored["status"]["ready"], true);
    fs::write(h.path("fail"), "").unwrap();
    assert!(h.change(Some(&next)).is_err());
    assert_eq!(h.status().unwrap()["status"]["ready"], false);
    assert!(h.acquire().is_err());
    assert_eq!(
        h.status().unwrap()["status"]["pending"],
        false,
        "both targets offline, no mount left to reconcile"
    );
    fs::remove_file(h.path("fail")).unwrap();
    assert_eq!(h.change(None).unwrap()["status"]["ready"], true);
}

thread_local! {static APPLIANCE:Fixture=Fixture::new();}
pub(super) fn root() -> PathBuf {
    APPLIANCE.with(|x| x.0.root.clone())
}

#[test]
fn appliance_enters_recovery_before_authorizing_a_lease() {
    assert!(acquire().is_err());
    let local = recover().unwrap();
    assert_eq!(status().unwrap(), local);
    let id = acquire().unwrap().id();
    assert_eq!(local["status"]["destination_id"], id.to_string());
    assert_eq!(switch(&json!({"kind":"unexpected"})), Err(INVALID));
    APPLIANCE.with(|x| x.profile("google_drive"));
    let target =
        switch(&json!({"kind":"google_drive","profile":"staff","path":"backups/one"})).unwrap();
    let l = acquire().unwrap();
    assert_eq!(target["status"]["destination_id"], l.id().to_string());
    l.publish(&format!("{}.rpt", Uuid::new_v4()), b"upload")
        .unwrap();
}

#[test]
fn mount_identity_and_options_are_checked_before_writing_or_unmounting() {
    let fixture = Fixture::new();
    let h = &fixture.0;
    h.change(None).unwrap();
    let info = h.path("proc/self/mountinfo");
    let old = fs::read_to_string(&info).unwrap();
    for changed in [format!("{old}{old}"), old.replace("nodev", "dev")] {
        fs::write(&info, changed).unwrap();
        assert!(h.acquire().is_err());
        assert_eq!(h.status().unwrap()["status"]["ready"], false);
    }
    fs::write(&info, &old).unwrap();
    let local = Target::Local {};
    let mut m = h.mount().unwrap().unwrap();
    for config in [
        json!({"kind":"smb","server":"files","profile":"staff","share":"root"}),
        json!({"kind":"nfs","server":"nas","path":"/"}),
        json!({"kind":"dropbox","profile":"staff"}),
    ] {
        assert!(h.pin(&Target::parse(&config).unwrap(), &m).is_err());
    }
    m.id += 1;
    assert!(h.pin(&local, &m).is_err());
    fs::remove_file(h.state("backups")).unwrap();
    fs::create_dir(h.state("backups")).unwrap();
    assert!(h.acquire().is_err());
    fs::write(&info, old.replace("/dev/sda", "/dev/foreign")).unwrap();
    assert!(h.change(Some(&json!({"kind":"local"}))).is_err());
    assert!(fs::read_to_string(&info).unwrap().contains("foreign"));
    assert_eq!(fs::read_dir(h.path(MOUNT)).unwrap().count(), 0);
}

#[test]
fn unsafe_profiles_are_not_offered_and_cannot_replace_a_working_target() {
    let fixture = Fixture::new();
    let h = &fixture.0;
    let profile = fixture.profile("smb");
    fs::write(
        profile.with_extension("json"),
        br#"{"server":"nas","share":"backup"}"#,
    )
    .unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o644)).unwrap();
    let parent = profile.parent().unwrap();
    fs::write(parent.join("-not-approved.conf"), "").unwrap();
    std::os::unix::fs::symlink(&profile, parent.join("link.conf")).unwrap();
    let target = json!({"kind":"smb","server":"nas","share":"backup","profile":"staff"});
    assert_eq!(h.change(Some(&target)), Err(PROFILE));
    assert_eq!(h.status().unwrap()["status"]["profiles"], json!([]));
}

#[test]
fn provider_inventory_is_bounded() {
    let fixture = Fixture::new();
    let h = &fixture.0;
    h.change(None).unwrap();
    let lease = h.acquire().unwrap();
    for _ in 0..4097 {
        fs::write(h.path(MOUNT).join(format!("{}.json", Uuid::new_v4())), "").unwrap();
    }
    assert_eq!(lease.records(), Err("too_many_backups"));
}

#[test]
fn missing_profile_or_boot_evidence_degrades_status_without_losing_selection() {
    let fixture = Fixture::new();
    let h = &fixture.0;
    let profile = fixture.profile("dropbox");
    let metadata = fs::metadata(&profile).unwrap();
    assert!(!private_profile(&metadata, metadata.uid().wrapping_add(1)));
    let target = json!({"kind":"dropbox","profile":"staff","path":"one"});
    h.change(Some(&target)).unwrap();
    fs::remove_file(profile).unwrap();
    assert_eq!(h.status().unwrap()["status"]["ready"], false);
    assert_eq!(h.acquire().err(), Some(PROFILE));
    fixture.profile("dropbox");
    fs::remove_file(h.path("/proc/sys/kernel/random/boot_id")).unwrap();
    assert!(h.acquire().is_err());
    let status = h.status().unwrap();
    assert_eq!(status["configuration"], target);
    assert_eq!(status["status"]["ready"], false);
}

#[test]
fn quota_is_distinct_from_an_unreachable_mount() {
    for error in [libc::ENOSPC, libc::EDQUOT] {
        assert_eq!(
            lease::storage(std::io::Error::from_raw_os_error(error)),
            "destination_full"
        );
    }
}

#[test]
fn mounted_cloud_cache_does_not_prove_readiness() {
    let fixture = Fixture::new();
    let h = &fixture.0;
    fixture.profile("google_drive");
    let old = h.change(None).unwrap();
    let cloud = json!({"kind":"google_drive","profile":"staff","path":"one"});
    fs::write(h.path("offline"), "").unwrap();
    assert_eq!(h.change(Some(&cloud)), Err(OFFLINE));
    let status = h.status().unwrap();
    assert_eq!(status["configuration"], old["configuration"]);
    assert_eq!(status["status"]["ready"], true);
    assert_eq!(status["status"]["error"], "switch_failed");
    fs::remove_file(h.path("offline")).unwrap();
    fs::write(h.path("delayed"), "").unwrap();
    assert_eq!(h.change(Some(&cloud)).unwrap()["configuration"], cloud);
    assert!(!h.path("delayed").exists());
    assert_eq!(fs::read_dir(h.path(MOUNT)).unwrap().count(), 0);
    fs::write(h.path("offline"), "").unwrap();
    assert_eq!(h.change(None), Err(OFFLINE));
    let unavailable = h.status().unwrap();
    assert_eq!(unavailable["configuration"], cloud);
    assert_eq!(unavailable["status"]["ready"], false);
    assert_eq!(
        h.change(Some(&old["configuration"])).unwrap()["configuration"],
        old["configuration"]
    );
}

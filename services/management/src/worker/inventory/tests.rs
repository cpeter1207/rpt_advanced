use super::*;
use std::{fs, path::PathBuf, time::Duration};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        save(
            &root.join("destination.json"),
            &json!({"active":{"boot":"this-boot","id":11}}),
        )
        .unwrap();
        Self(root)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn online() -> Result<Value> {
    Ok(
        json!({"status":{"active_destination_id":Uuid::nil(),"mount_id":11,"ready":true,"pending":false}}),
    )
}
fn verified() -> Result<Value> {
    Ok(json!([{"destination_id":Uuid::nil(),"backup_id":"first"}]))
}

fn refresh(
    root: &Path,
    mut reply: impl FnMut(&Value),
    status: fn() -> Result<Value>,
    mut verify: impl FnMut() -> Result<Value> + Send,
    wait: Duration,
) -> Result<()> {
    scan(root, &mut reply, status, &mut verify, wait)
}

#[test]
fn fast_reads_verify_again_and_never_return_a_missing_backup() {
    let root = Fixture::new();
    let mut replies = Vec::new();
    let mut reply = |value: &Value| replies.push(value.clone());
    let wait = Duration::from_secs(2);
    refresh(&root.0, &mut reply, online, verified, wait).unwrap();
    refresh(&root.0, &mut reply, online, || Ok(json!([])), wait).unwrap();
    assert_eq!(
        refresh(
            &root.0,
            &mut reply,
            online,
            || Err("destination_unavailable"),
            wait
        ),
        Err("destination_unavailable")
    );
    assert_eq!(replies, [verified().unwrap(), json!([])]);
}

#[test]
fn only_one_slow_scan_survives_timeout_while_other_jobs_can_run() {
    let root = Fixture::new();
    let (release, blocked) = std::sync::mpsc::channel();
    let notify = |value: &Value| {
        assert_eq!(value, &Value::Null);
        let _regular = super::super::lock(&root.0).unwrap();
        assert_eq!(
            refresh(&root.0, |_| panic!(), online, || panic!(), Duration::ZERO),
            Err("unavailable")
        );
        release.send(()).unwrap();
    };
    refresh(
        &root.0,
        notify,
        online,
        move || {
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            verified()
        },
        Duration::ZERO,
    )
    .unwrap();
    let mut result = None;
    refresh(
        &root.0,
        |v| result = Some(v.clone()),
        online,
        || panic!(),
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(result.unwrap(), verified().unwrap());
}

#[test]
fn a_changed_or_unavailable_mount_never_answers_from_a_previous_scan() {
    let root = Fixture::new();
    let online_state = online().unwrap();
    let key = generation(&root.0, &online_state).unwrap();
    let cache = root.0.join("inventory/verified.json");
    fs::create_dir(cache.parent().unwrap()).unwrap();
    let seed = |checked| {
        save(
            &cache,
            &json!(Snapshot {
                key: key.clone(),
                checked,
                rows: verified().unwrap()
            }),
        )
        .unwrap();
    };
    for (property, value) in [
        ("pending", json!(true)),
        ("active_destination_id", Value::Null),
    ] {
        let mut unavailable = online().unwrap();
        unavailable["status"][property] = value;
        assert_eq!(generation(&root.0, &unavailable), Err(DOWN));
    }
    seed(SystemTime::UNIX_EPOCH);
    assert!(take(&cache, &key, true).unwrap().is_none());
    seed(SystemTime::now());
    assert!(take(&cache, &key, false).unwrap().is_none());
    for field in ["mount_id", "active_destination_id"] {
        let mut changed = online().unwrap();
        changed["status"][field] = json!(12);
        seed(SystemTime::now());
        assert!(
            take(&cache, &generation(&root.0, &changed).unwrap(), true)
                .unwrap()
                .is_none()
        );
    }
    for journal in ["job.json", "destination.json"] {
        let old = generation(&root.0, &online_state).unwrap();
        save(
            &cache,
            &json!(Snapshot {
                key: old,
                checked: SystemTime::now(),
                rows: verified().unwrap()
            }),
        )
        .unwrap();
        save(&root.0.join(journal), &json!({"new":true})).unwrap();
        let mut actual = None;
        refresh(
            &root.0,
            |v| actual = Some(v.clone()),
            online,
            || Ok(json!([])),
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(actual.unwrap(), json!([]));
    }
    save(&cache, &json!({})).unwrap();
    assert!(take(&cache, &key, true).unwrap().is_none());
    assert!(!cache.exists());
}

#[test]
fn verification_racing_with_publication_or_offline_state_is_discarded() {
    let root = Fixture::new();
    let wait = Duration::from_secs(2);
    assert_eq!(
        refresh(
            &root.0,
            |_| panic!(),
            online,
            || {
                save(&root.0.join("job.json"), &json!({"completed":true})).unwrap();
                verified()
            },
            wait
        ),
        Err(DOWN)
    );
    let offline = || Ok(json!({"status":{"active_destination_id":Uuid::nil(),"ready":false}}));
    assert_eq!(
        refresh(&root.0, |_| panic!(), offline, verified, wait),
        Err(DOWN)
    );
    let (release, blocked) = std::sync::mpsc::channel();
    assert_eq!(
        refresh(
            &root.0,
            |v| {
                assert_eq!(v, &Value::Null);
                release.send(()).unwrap();
            },
            online,
            move || {
                blocked.recv_timeout(wait).unwrap();
                Err("destination_unavailable")
            },
            Duration::ZERO
        ),
        Err("destination_unavailable")
    );
    assert!(!root.0.join("inventory/verified.json").exists());
}

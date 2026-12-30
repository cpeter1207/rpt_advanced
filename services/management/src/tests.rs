//! Exercise systemd entrypoints with no live configuration or accounts.
use super::*;
use std::fs;

#[test]
fn roles_respect_the_store_lease_and_fixed_targets() {
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&root).unwrap();
    let run = |args: &[&str]| {
        entry(
            &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            &root,
            &root,
            &root,
        )
    };
    assert_eq!(run(&[]), Err("usage"));
    assert_eq!(run(&["serve"]), Err("credentials"));
    assert_eq!(run(&["tick"]), Ok(()));
    assert_eq!(run(&["tick"]), Ok(()));
    assert!(run(&["export", "relative"]).is_err());
    assert!(run(&["job"]).is_err());
    assert!(run(&["destination"]).is_ok());
    run(&["offline"]).unwrap();
    run(&["finish"]).unwrap();
    let lease = worker::lock(&root).unwrap();
    // An edit can own the ledger during the timer's regular poll.
    let before = fs::read(root.join("ledger.json")).unwrap();
    assert_eq!(run(&["tick"]), Ok(()));
    assert_eq!(fs::read(root.join("ledger.json")).unwrap(), before);
    assert_eq!(run(&["offline"]), Err("busy"));
    drop(lease);
    fs::remove_dir_all(root).unwrap();
}

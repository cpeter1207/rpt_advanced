//! All commands point at the per-thread fixture; never contact the host manager.
use super::*;
use crate::system::tests::root;
use std::fs;

pub(crate) fn fixture() -> std::path::PathBuf {
    fs::write(
        root().join("usr/bin/systemctl"),
        r#"set -eu
cd "$(dirname "$0")/../.."
case "$1" in
    list-unit-files) cat files;;
    list-units) cat units;;
    *) printf '%s\n' "$@" > arguments; test ! -f fail;;
esac"#,
    )
    .unwrap();
    fs::write(
        root().join("files"),
        "nginx.service enabled enabled\nhelper.service disabled enabled\ntest@.service disabled enabled\nold.service alias -\nother.socket enabled -\n",
    ).unwrap();
    fs::write(
        root().join("units"),
        "nginx.service loaded active running Web server\nlogger@home.service loaded active running Log daemon\nbad.service loaded failed failed Error\nmissing.service not-found inactive dead n/a\nother.socket loaded active running Socket\n",
    ).unwrap();
    root()
}

#[test]
fn includes_running_instances_and_inactive_files_once() {
    fixture();
    assert_eq!(
        list().unwrap(),
        json!({"items":[
            {"unit":"bad.service","state":"failed","description":"Error","enabled":"transient"},
            {"unit":"helper.service","state":"inactive","description":"","enabled":"disabled"},
            {"unit":"logger@home.service","state":"running","description":"Log daemon","enabled":"transient"},
            {"unit":"nginx.service","state":"running","description":"Web server","enabled":"enabled"}
        ]})
    );
}

#[test]
fn actions_only_target_a_single_observed_service() {
    fixture();
    for unit in [
        "--help.service",
        ".service",
        "other.socket",
        "*@home.service",
        "/tmp/name.service",
        "test\n.service",
        "hello world.service",
        &"x".repeat(256),
    ] {
        assert_eq!(validate(unit, "start"), Err("invalid"));
    }
    assert_eq!(apply("nginx.service", "reload"), Err("invalid"));
    assert_eq!(apply("unknown.service", "start"), Err("missing"));
    assert_eq!(apply("logger@home.service", "enable"), Err("invalid"));
    let args = root().join("arguments");
    assert!(!args.exists());
    for (unit, operation) in [
        ("helper.service", "start"),
        ("nginx.service", "stop"),
        ("logger@home.service", "restart"),
        ("helper.service", "enable"),
        ("nginx.service", "disable"),
    ] {
        assert_eq!(
            apply(unit, operation).unwrap(),
            json!({"unit":unit,"operation":operation})
        );
        assert_eq!(
            fs::read_to_string(&args).unwrap(),
            format!("--no-pager\n--no-ask-password\n{operation}\n--\n{unit}\n")
        );
    }
    fs::write(root().join("fail"), "").unwrap();
    assert_eq!(apply("nginx.service", "restart"), Err(FAILURE));
}

#[test]
fn reject_broken_or_unavailable_inventory() {
    fixture();
    fs::write(root().join("files"), "bad").unwrap();
    assert_eq!(list(), Err(FAILURE));
    fs::write(root().join("files"), "\n").unwrap();
    assert_eq!(list(), Err(FAILURE));
    fs::write(root().join("files"), "").unwrap();
    for text in ["\n", "one", "one two", "one two three"] {
        fs::write(root().join("units"), text).unwrap();
        assert_eq!(list(), Err(FAILURE));
    }
    fs::write(root().join("units"), [255]).unwrap();
    assert_eq!(list(), Err(FAILURE));
    fs::remove_file(root().join("files")).unwrap();
    assert_eq!(apply("nginx.service", "stop"), Err(FAILURE));
}

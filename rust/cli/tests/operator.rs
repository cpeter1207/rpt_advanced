//! Exercise the operator's installed entry point against a mutually authenticated listener.
use std::process::Command;

#[test]
fn station_reload_requires_the_service_invocation() {
    let result = Command::new(env!("CARGO_BIN_EXE_rpt-advanced-cli"))
        .arg("station-reload")
        .env_remove("MAINPID")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("MAINPID")
    );
}

#[test]
fn discovers_status_over_authenticated_hal() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/discovery.py");
    let status = Command::new("python3")
        .args([script, env!("CARGO_BIN_EXE_rpt-advanced-cli")])
        .status()
        .expect("start loopback discovery fixture");
    assert!(status.success(), "operator discovery contract failed");
}

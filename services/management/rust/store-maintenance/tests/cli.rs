//! Exercise the installed command's usage exit before any provider is loaded.
use std::process::Command;

#[test]
fn missing_command_reports_usage_on_standard_error() {
    let result = Command::new(env!("CARGO_BIN_EXE_rpt-advanced-store"))
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    let error = String::from_utf8(result.stderr).unwrap();
    assert!(error.starts_with("Protected-store command unavailable or invalid."));
    assert!(error.contains("init ROOT UUID KEY_ID"));
}

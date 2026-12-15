//! An arbitrary argument cannot select a program, path or unit.
#[test]
fn no_arbitrary_command_dispatch() {
    for args in [vec![], vec!["restart", "anything"]] {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_rpt-advanced-management"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, b"management: usage\n");
    }
}

/// Read the native dpkg state using the same commands as the released binary.
/// No index refresh or package change is allowed for a read.
#[test]
fn inventory_and_credentials_without_an_appliance() {
    use rpt_advanced_management::system;
    let packages = system::inventory().unwrap();
    assert!(
        packages
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "dpkg")
    );
    if std::env::var_os("CREDENTIALS_DIRECTORY").is_none() {
        assert_eq!(system::active_revision(), Err("credentials_unavailable"));
    }
}

//! Exercise the same transport projection consumed by the local station and API.
#![cfg(target_os = "linux")]
use rptadv_peer_support::https::TransportProfile;
use serde_json::{Value, json};
use std::process::Command;

#[path = "support/https_pki.rs"]
mod pki;

fn example() -> Value {
    let bytes = include_bytes!("../../../examples/rpt_advanced.service.json");
    serde_json::from_slice(bytes).unwrap()
}

fn profile(value: &Value) -> Result<TransportProfile, rptadv_peer_support::https::TransportError> {
    TransportProfile::decode(&serde_json::to_vec(value).unwrap())
}

#[test]
fn transport_uses_only_provisioned_fields_and_the_existing_limits() {
    let mut value = example();
    assert_eq!(
        profile(&value).unwrap().listen().to_string(),
        "127.0.0.1:8443"
    );
    for (field, bad) in [
        ("listen", json!("192.0.2.5:8443")),
        ("authorities", json!([])),
        ("server_chain", json!([])),
        ("client_issuers", json!([])),
        ("clients", json!([])),
        ("origins", json!(vec!["https://host"; 33])),
        ("unknown", json!(true)),
    ] {
        let mut input = example();
        input[field] = bad;
        assert!(profile(&input).is_err(), "{field}");
    }
    value["clients"][0]["assume_admin"] = json!(true);
    assert!(profile(&value).is_err());
    for invalid in [
        b"null".as_slice(),
        br#"{"listen":"first","listen":"second"}"#,
        b"{",
    ] {
        assert!(TransportProfile::decode(invalid).is_err());
    }
    assert!(TransportProfile::decode(&vec![b' '; 65537]).is_err());
}

#[test]
fn station_trust_does_not_require_the_frontend_private_key() {
    if std::env::var_os("RPTADV_TEST_TLS_CHILD").is_some() {
        let mut input = example();
        assert!(profile(&input).unwrap().station_trust().is_ok());
        input["refresh_client_pins"] = json!(true);
        let _ = rptadv_peer_support::https::StationIngress::new(std::sync::Arc::new(
            profile(&input).unwrap().station_trust().unwrap(),
        ));
        input["clients"][0]["browser_principal_proxy"] = json!(true);
        let config = profile(&input).unwrap();
        let (identity, _, _) = config.transport().unwrap();
        identity.validate().unwrap();
        input["server_key"] = json!("unavailable");
        let config = profile(&input).unwrap();
        assert!(config.station_trust().is_ok());
        assert!(config.transport().is_err());
        return;
    }
    let fixture = pki::Pki::new();
    for (name, bytes) in [
        ("server-leaf", fixture.cert("server").to_vec()),
        ("server-key", fixture.key("server").secret_der().to_vec()),
        ("operator-leaf", fixture.cert("cli").to_vec()),
        ("client-ca", fixture.cert("client").to_vec()),
    ] {
        use std::os::unix::fs::PermissionsExt;
        let path = fixture.0.join(format!("rpt-advanced.tls.{name}"));
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o400)).unwrap();
    }
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "station_trust_does_not_require_the_frontend_private_key",
            "--nocapture",
        ])
        .env("CREDENTIALS_DIRECTORY", &fixture.0)
        .env("RPTADV_TEST_TLS_CHILD", "1")
        .status()
        .unwrap();
    assert!(status.success());
}

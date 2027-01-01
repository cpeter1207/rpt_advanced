//! Exercise every mutation through a fixed nmcli stand-in. No radio, D-Bus,
//! real profile or station route is opened by the test process.
use super::*;
use std::fs;

const WIRED: &str = "15602941-a375-40b9-b668-a2f14db04561";
const SAVED: &str = "15602941-a375-40b9-b668-a2f14db04562";
const CURRENT: &str = "15602941-a375-40b9-b668-a2f14db04563";

pub(crate) fn mock() {
    fs::write(super::super::tests::root().join("usr/bin/nmcli"),r#"set -eu
cd "$(dirname "$0")/../.."
echo "$@" >>events
case "$*" in
    *"device status") printf 'dummy:bridge:connected:virtual\neth0:ethernet:connected:wired\nwlan0:wifi:connected:mobile\n';;
    *"wifi list --rescan yes") printf 'wlan0::--:12\nwlan0:Camp\\:west:WPA2:96\nwlan0:Camp\\:west:WPA2:70\nwlan0:Shop\\\\2:--:45\n';;
    *"connection show uuid "*) printf 'eth0\nauto\n\n\n\n';;
    *"connection show")
        echo 'invalid'
        echo 'skip:vpn::no:1:vpn'
        echo '15602941-a375-40b9-b668-a2f14db04561:802-3-ethernet:eth0:yes:1:wired'
        echo '15602941-a375-40b9-b668-a2f14db04562:wifi::no:10:Camp\:west'
        echo '15602941-a375-40b9-b668-a2f14db04563:802-11-wireless:wlan0:yes:-4:mobile';;
    *"connection up uuid "*)
        if test -f fail; then exit 1; fi
        case "$*" in *passwd-file*) grep -qx '802-11-wireless-security.psk:TEST-ONLY' || exit 1;; esac;;
esac"#).unwrap();
}

fn events() -> String {
    fs::read_to_string(super::super::tests::root().join("events")).unwrap()
}

fn join(security: &str, password: &str) -> Value {
    json!({"action":"join","device":"wlan0","ssid":"Camp:west","priority":19,"security":security,"password":password})
}

#[test]
fn discovery_and_join() {
    assert_eq!(handle(Value::Null), Err(DOWN));
    mock();
    let view = handle(Value::Null).unwrap();
    assert_eq!(view["devices"].as_array().unwrap().len(), 2);
    assert_eq!(view["profiles"].as_array().unwrap().len(), 3);
    assert_eq!(view["networks"], json!([]));
    let scan = handle(json!({"action":"scan"})).unwrap();
    assert_eq!(
        scan["networks"],
        json!([
            {"device":"wlan0","ssid":"Camp:west","security":"WPA2","signal":"96"},
            {"device":"wlan0","ssid":"Shop\\2","security":"--","signal":"45"}
        ])
    );
    handle(join("open", "")).unwrap();
    handle(join("wpa-psk", "TEST-ONLY")).unwrap();
    handle(join("sae", "TEST-ONLY")).unwrap();
    assert!(!events().contains("TEST-ONLY"));
    for request in [
        join("unknown", "value"),
        join("wpa-psk", ""),
        join("open", "\n"),
    ] {
        assert_eq!(handle(request), Err(BAD));
    }
    let mut oversized = join("open", "");
    oversized["ssid"] = json!("x".repeat(33));
    assert_eq!(handle(oversized), Err(BAD));
    let mut hidden = join("open", "");
    hidden["ssid"] = json!("");
    assert_eq!(handle(hidden.clone()), Err(BAD));
    hidden["ssid"] = json!("a\n");
    assert_eq!(handle(hidden), Err(BAD));
    fs::write(super::super::tests::root().join("fail"), "").unwrap();
    assert_eq!(handle(join("sae", "TEST-ONLY")), Err(DOWN));
    assert!(events().contains("connection delete uuid"));
}

#[test]
fn edits_and_release() {
    mock();
    let mut row = json!({"action":"configure","id":WIRED,"method":"manual","address":"192.0.2.4/24,192.0.2.5/24","gateway":"192.0.2.1","dns":"192.0.2.53 192.0.2.54","autojoin":true,"priority":7});
    handle(row.clone()).unwrap();
    let log = events();
    assert!(log.contains("ipv4.addresses 192.0.2.4/24,192.0.2.5/24 ipv4.gateway 192.0.2.1 ipv4.dns 192.0.2.53,192.0.2.54"));
    assert!(log.contains("connection modify --temporary uuid"));
    row["id"] = json!(SAVED);
    row["autojoin"] = json!(false);
    row["method"] = json!("auto");
    row["dns"] = json!("");
    handle(row.clone()).unwrap();
    assert!(events().contains("connection.autoconnect no connection.autoconnect-priority 7"));
    row["method"] = json!("disabled");
    assert_eq!(handle(row.clone()), Err(BAD));
    row["method"] = json!("manual");
    for (key, value) in [
        ("gateway", "invalid"),
        ("address", "invalid"),
        ("address", "bad/3"),
        ("address", "192.0.2.1/33"),
        ("dns", "bad"),
    ] {
        let mut bad = row.clone();
        bad[key] = json!(value);
        assert_eq!(handle(bad), Err(BAD));
    }
    assert_eq!(
        handle(json!({"action":"connect","id":SAVED,"device":"eth0"})),
        Err(BAD)
    );
    assert_eq!(
        handle(json!({"action":"connect","id":Uuid::nil(),"device":"eth0"})),
        Err(BAD)
    );
    handle(json!({"action":"connect","id":SAVED,"device":"wlan0"})).unwrap();
    for id in [WIRED, CURRENT] {
        assert_eq!(handle(json!({"action":"forget","id":id})), Err(BAD));
    }
    handle(json!({"action":"forget","id":SAVED})).unwrap();
    assert_eq!(handle(json!({"action":"bogus"})), Err(BAD));
    row["id"] = json!(WIRED);
    fs::write(super::super::tests::root().join("fail"), "").unwrap();
    assert_eq!(handle(row), Err(DOWN));
    assert!(events().contains("connection reload"));
}

#[test]
fn invalid_data_is_handled_without_leaking_output() {
    mock();
    assert_eq!(rows("trail\\").next().unwrap(), vec!["trail\\"]);
    fs::write(
        super::super::tests::root().join("usr/bin/nmcli"),
        "printf '\\377'",
    )
    .unwrap();
    assert_eq!(run(&[]), Err(DOWN));
    fs::write(
        super::super::tests::root().join("usr/bin/nmcli"),
        "printf 'a:wifi::no:NaN:name\\n'",
    )
    .unwrap();
    assert_eq!(profiles(), Err(DOWN));
}

#[test]
fn discovery_skips_incomplete_rows_and_preserves_each_radio_and_security_mode() {
    fs::write(
        super::super::tests::root().join("usr/bin/nmcli"),
        r#"case "$*" in
    *"device status") printf 'eth0:ethernet:connected\nwlan0:wifi:disconnected:\n' ;;
    *"wifi list --rescan yes")
        printf 'wlan0:partial:WPA2\nwlan0:Camp:WPA2:92\nwlan1:Camp:WPA2:87\nwlan0:Camp:--:66\n' ;;
esac"#,
    )
    .unwrap();
    assert_eq!(
        devices().unwrap(),
        vec![json!({"name":"wlan0","type":"wifi","state":"disconnected","connection":""})]
    );
    assert_eq!(
        scan().unwrap(),
        vec![
            json!({"device":"wlan0","ssid":"Camp","security":"WPA2","signal":"92"}),
            json!({"device":"wlan1","ssid":"Camp","security":"WPA2","signal":"87"}),
            json!({"device":"wlan0","ssid":"Camp","security":"--","signal":"66"}),
        ]
    );
}

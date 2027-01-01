//! All commands resolve to fixture scripts under the test's private root.
use super::*;

pub(crate) fn fixture() {
    fs::write(
        path("usr/bin/timedatectl"),
        r#"
cd "$(dirname "$0")/../.."
echo "$@" >>changes
case "$3" in
    Timezone) echo Europe/Paris ;;
    NTP) echo yes ;;
esac
if [ "$1" = list-timezones ]; then
    printf 'Europe/Paris\nAmerica/Chicago\nEtc/UTC\n'
fi
"#,
    )
    .unwrap();
    fs::write(path("usr/bin/date"), "echo 2026-12-31T09:02:01").unwrap();
    fs::write(
        path("usr/bin/systemctl"),
        r#"cd "$(dirname "$0")/../.."
echo "$@" >>changes"#,
    )
    .unwrap();
}

#[test]
fn invalid_input_cannot_supply_extra_commands_or_directives() {
    assert_eq!(validate_clock("", "", false, None), Err(INVALID));
    assert_eq!(
        validate_clock(&"z".repeat(129), "", true, None),
        Err(INVALID)
    );
    assert_eq!(validate_clock("--help", "", true, None), Err(INVALID));
    assert_eq!(validate_clock("../etc", "", false, None), Err(INVALID));
    assert_eq!(
        validate_clock("UTC", &"z".repeat(1025), true, None),
        Err(INVALID)
    );
    for host in [
        "-x",
        "x-",
        "test..org",
        "foo..",
        "bad%h",
        "x\nFallbackNTP=test",
        "a/b",
    ] {
        assert_eq!(configure_clock("UTC", host, true, None), Err(INVALID));
    }
    for value in [
        "1",
        "2026-12-31 07:31",
        "2026-12-3A T12:12",
        "2026-12-3xT15:22",
    ] {
        assert_eq!(validate_clock("UTC", "", false, Some(value)), Err(INVALID));
    }
    assert_eq!(
        validate_clock("UTC", "", true, Some("2026-12-31T07:31")),
        Err(INVALID)
    );
    assert!(!path("changes").exists());
}

#[test]
fn network_and_manual_time_are_mutually_exclusive() {
    fixture();
    assert_eq!(
        clock_status().unwrap(),
        json!({
            "timezone":"Europe/Paris","ntp":true,"now":"2026-12-31T09:02:01",
            "zones":["Europe/Paris","America/Chicago","Etc/UTC"],"pool":""
        })
    );
    assert_eq!(
        configure_clock("Missing/Zone", "", true, None),
        Err(INVALID)
    );
    let pool = "home-net.example.org.   192.0.2.2 2001:db8::1";
    configure_clock("America/Chicago", pool, true, None).unwrap();
    assert_eq!(
        clock_status().unwrap()["pool"],
        "home-net.example.org. 192.0.2.2 2001:db8::1"
    );
    let changes = fs::read_to_string(path("changes")).unwrap();
    assert!(changes.contains(
        "set-timezone America/Chicago\nset-ntp true\nrestart systemd-timesyncd.service\n"
    ));
    assert!(!changes.contains("set-time "));
    configure_clock("Etc/UTC", "", false, None).unwrap();
    assert!(
        fs::read_to_string(path("changes"))
            .unwrap()
            .ends_with("set-ntp false\n")
    );
    configure_clock("Etc/UTC", "", false, Some("2026-12-31T22:32:11")).unwrap();
    configure_clock("Etc/UTC", "", false, Some("2026-12-31T22:33")).unwrap();
    let changes = fs::read_to_string(path("changes")).unwrap();
    assert!(changes.contains("set-ntp false\nset-time 2026-12-31 22:32:11\n"));
    assert!(changes.ends_with("set-time 2026-12-31 22:33\n"));
    assert_eq!(
        fs::read_to_string(timesync()).unwrap(),
        "[Time]\nNTP=\nNTP=\n"
    );
    fs::write(timesync(), "# comment").unwrap();
    assert_eq!(clock_status().unwrap()["pool"], "");
}

#[test]
fn storage_and_service_failures_are_reported() {
    assert_eq!(clock_status(), Err(UNAVAILABLE));
    fixture();
    fs::create_dir_all(timesync()).unwrap();
    assert_eq!(clock_status(), Err(UNAVAILABLE));
    assert_eq!(
        configure_clock("Etc/UTC", "time.example", true, None),
        Err(UNAVAILABLE)
    );
    assert!(!timesync().with_extension("tmp").exists());
    fs::remove_dir(timesync()).unwrap();
    fs::write(
        path("usr/bin/systemctl"),
        r#"cd "$(dirname "$0")/../.."
echo "$@" >>changes"#,
    )
    .unwrap();
    assert_eq!(configure_clock("Etc/UTC", "", true, None), Err(UNAVAILABLE));
}

//! Shared Host uses the existing live radio handle for station site observations.
use super::*;
use crate::site::{acquisition::Acquisition, radio::RadioSite};
use rpt_advanced_core::{
    config::resources::candidate::{ResourceKind as Kind, ResourceScope},
    site::ReadingQuality,
};

use crate::fixture::station::{self, LOCAL, SECOND_LOCAL};
use crate::management::PreparedConfiguration;
use serde_json::{Value, json};

type Row = (&'static str, Kind, &'static str, Value);

fn bridge_interface(device: &str) -> Value {
    json!({"audio":{"device_identifier":device},"gpio":{"wiring_profile":"dudeusb","pins":{"7":"out0","8":"in"}}})
}

fn pin(kind: Kind, key: &'static str, number: u8) -> Row {
    (
        LOCAL,
        kind,
        key,
        json!({"enabled":true,"source":{"type":"interface","node":"1000","property":format!("/gpio/pins/{number}")}}),
    )
}

fn bank_config(extra: &[Row], second: bool, pulse_ms: u64) -> PreparedConfiguration {
    let mut relay = pin(Kind::Output, "relay", 7);
    relay.3["startup_state"] = json!("on");
    relay.3["timing"] = json!({"pulse_ms":pulse_ms});
    let mut rows = vec![(LOCAL, Kind::Interface, "", bridge_interface("3-1")), relay];
    rows.extend_from_slice(extra);
    let mut stations = vec![(LOCAL, "1000", json!({}))];
    if second {
        rows.push((SECOND_LOCAL, Kind::Interface, "", bridge_interface("3-2")));
        stations.push((SECOND_LOCAL, "2000", json!({})));
    }
    station::prepare(&stations, &rows)
}

fn door() -> Row {
    pin(Kind::Input, "door", 8)
}

fn notice() -> Row {
    (
        LOCAL,
        Kind::Message,
        "notice",
        json!({"locales":{"en-US":{"text":"Notice","tts":"Notice","morse":"E"}}}),
    )
}

struct BankFixture {
    generation: u64,
    mask: u32,
    high: u32,
    input_high: u32,
    observed_at_ms: u64,
    writes: Vec<(u32, u32)>,
}
static BANK: Mutex<BankFixture> = Mutex::new(BankFixture {
    generation: 7,
    mask: 0,
    high: 0,
    input_high: 0,
    observed_at_ms: 0,
    writes: Vec::new(),
});
unsafe extern "C" fn bank_snapshot(
    _: *mut c_void,
    _: *mut c_void,
    _: u32,
    result: *mut abi::UrpAstSiteSnapshot,
) -> i32 {
    let state = BANK.lock().unwrap();
    unsafe {
        (*result).generation = state.generation;
        (*result).output_mask = 0xff;
        (*result).input_mask = 0xff;
        (*result).input_high_mask = state.input_high;
        (*result).input_quality = 1;
        (*result).observed_at_ms = state.observed_at_ms;
        (*result).snapshot_at_ms = state.observed_at_ms;
        (*result).observed_at_valid = 1;
        (*result).claimed_mask = state.mask;
        (*result).requested_high_mask = state.high;
        (*result).submitted_high_mask = state.high;
        (*result).serviced_high_mask = state.high;
        (*result).submitted_generation = state.generation;
        (*result).serviced_generation = state.generation;
    }
    0
}
unsafe extern "C" fn bank_bind(
    _: *mut c_void,
    _: *mut c_void,
    _: u32,
    value: *const abi::UrpAstSiteBinding,
) -> i32 {
    let value = unsafe { &*value };
    let mut state = BANK.lock().unwrap();
    assert_eq!(value.generation, state.generation);
    let added = value.output_mask & !state.mask;
    state.high = (state.high & !added) | (value.initial_high_mask & added);
    state.mask = value.output_mask;
    state.generation += 13;
    let write = (state.mask, state.high);
    state.writes.push(write);
    0
}
unsafe extern "C" fn bank_publish(
    _: *mut c_void,
    _: *mut c_void,
    _: u32,
    value: *const abi::UrpAstSiteRequest,
) -> i32 {
    let value = unsafe { &*value };
    let mut state = BANK.lock().unwrap();
    assert_eq!(value.generation, state.generation);
    state.high = value.high_mask;
    let write = (state.mask, state.high);
    state.writes.push(write);
    0
}
fn bank_host() -> Host {
    bank_host_with(&[], false, 500)
}
fn bank_host_with(extra: &[Row], second: bool, pulse_ms: u64) -> Host {
    bank_host_with_publish(bank_config(extra, second, pulse_ms), bank_publish)
}
fn bank_host_with_publish(
    configuration: PreparedConfiguration,
    publish: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        u32,
        *const abi::UrpAstSiteRequest,
    ) -> i32,
) -> Host {
    *BANK.lock().unwrap() = BankFixture {
        generation: 7,
        mask: 0,
        high: 0,
        input_high: 0,
        observed_at_ms: 0,
        writes: Vec::new(),
    };
    let mut table = unsafe { crate::fixture::host_descriptor().read() };
    table.context = ptr::without_provenance_mut(1);
    table.asl_provider = &crate::fixture::asl::PROVIDER;
    table.radio_site_snapshot = Some(bank_snapshot);
    table.radio_site_bind = Some(bank_bind);
    table.radio_site_publish = Some(publish);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let mut host = Host::fixture_start_with_site(
        configuration,
        media(),
        services,
        Instant::now(),
        clock(),
        Some(crate::site::backends::endpoint::tests::backends()),
    )
    .unwrap();
    host.poll_sites(0);
    host.poll_sites(1);
    assert_eq!(BANK.lock().unwrap().high, 0x40);
    host
}

#[test]
fn site_host_alarm_actions_do_not_wait_for_full_telemetry_queue() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = bank_host_with(
        &[
            door(),
            (
                LOCAL,
                Kind::Allstarlink,
                "",
                json!({"enabled":true,"node_number":1000}),
            ),
            (
                LOCAL,
                Kind::Alarm,
                "open",
                json!({"enabled":true,"source":"door","condition":"inactive","on_trip":["output:relay:off","inhibit:on","macro:stop"],"trip_message":"notice","repeat_message":"notice","timing":{"repeat_interval_ms":1}}),
            ),
            (
                LOCAL,
                Kind::Macro,
                "stop",
                json!({"actions":[{"action":"connect","parameter":"2000"}]}),
            ),
            notice(),
        ],
        false,
        500,
    );
    for _ in 0..4 {
        assert!(host.runtime.queue_named_message(LOCAL, "notice").unwrap());
    }
    assert!(!host.runtime.queue_named_message(LOCAL, "notice").unwrap());
    let mut operations = Vec::new();
    for now_ms in 10..14 {
        let clock = RuntimeClock { now_ms, ..clock() };
        host.pump(clock).unwrap();
        assert!(host.take_site_links().is_empty());
        if let Some((effect, receipt)) = host.runtime.advance_commands(LOCAL, clock).unwrap() {
            operations.push((LOCAL.to_owned(), effect));
            receipt.settle(true);
        }
    }
    let snapshot = host.runtime.node(LOCAL).unwrap().site().snapshot(14);
    assert!(snapshot.alarms["open"].active);
    assert!(snapshot.transmit_inhibited);
    assert_eq!(BANK.lock().unwrap().high, 0);
    assert_eq!(
        operations.len(),
        1,
        "repeated notices must not replay actions"
    );
    assert!(matches!(&operations[0].1, LinkEffect::Connect(attempt) if attempt.remote() == "2000"));
    drop(operations);
    // Site pins must be released while the radio owner still services commands.
    for now in 14..20 {
        if host.site_shutdown(now) == Ok(true) {
            break;
        }
    }
    assert_eq!(host.site_shutdown(20), Ok(true));
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    let mut audio = [0.25; 48];
    let keyed = owners
        .1
        .acquire()
        .unwrap()
        .state()
        .controller
        .process_audio(true, false, &[], &mut audio);
    assert!(!keyed);
    assert_eq!(audio, [0.0; 48]);
    lease.lock().unwrap().owners = Some(owners);
    for now in 20..28 {
        if host.stop(now) {
            break;
        }
    }
    assert!(host.fixture_stop(28));
}

#[test]
fn reset_alarm_notice_uses_the_originating_macro_deadline() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for (dispatch_delay, notice_delay) in [(0, 100), (0, 101), (101, 0)] {
        let mut contact = door();
        contact.3["timing"] = json!({"debounce_ms":0});
        let mut host = bank_host_with(
            &[
                contact,
                notice(),
                (
                    LOCAL,
                    Kind::Command,
                    "",
                    json!({"macro_limits":{"timing":{"max_duration_ms":100}}}),
                ),
                (
                    LOCAL,
                    Kind::Macro,
                    "reset",
                    json!({"actions":[{"action":"reset_alarm","name":"open"}]}),
                ),
                (
                    LOCAL,
                    Kind::Alarm,
                    "open",
                    json!({"enabled":true,"source":"door","condition":"inactive","latched":true,"clear_message":"notice"}),
                ),
            ],
            false,
            500,
        );
        let mut now = clock();
        host.advance_sites(now);
        assert!(
            host.runtime
                .node(LOCAL)
                .unwrap()
                .site()
                .snapshot(now.now_ms)
                .alarms["open"]
                .active
        );
        now.now_ms += 1;
        {
            let mut bank = BANK.lock().unwrap();
            bank.input_high = 0x80;
            bank.observed_at_ms = now.now_ms;
        }
        host.advance_sites(now);
        assert!(
            host.runtime
                .node(LOCAL)
                .unwrap()
                .site()
                .snapshot(now.now_ms)
                .alarms["open"]
                .reset_ready
        );
        host.runtime
            .equipment_macro(LOCAL, "reset", None, now)
            .unwrap();
        let (effect, receipt) = host.runtime.advance_commands(LOCAL, now).unwrap().unwrap();
        now.now_ms += dispatch_delay;
        let delivered = host.immediate(LOCAL, effect, now);
        receipt.settle(delivered.is_ok());
        if dispatch_delay > 100 {
            assert_eq!(delivered, Err(RuntimeError::Rejected));
            let status = host.status_text(LOCAL).unwrap();
            assert!(
                status
                    .lines()
                    .any(|line| line.contains("alarm open active=true")
                        && line.contains("reset-ready=true")),
                "{status}"
            );
            assert!(host.fixture_stop(now.now_ms));
            continue;
        }
        delivered.unwrap();
        assert!(host.runtime.advance_commands(LOCAL, now).unwrap().is_none());
        assert!(
            !host
                .runtime
                .node(LOCAL)
                .unwrap()
                .site()
                .snapshot(now.now_ms)
                .alarms["open"]
                .active
        );

        now.now_ms += notice_delay;
        let expired = notice_delay > 100;
        host.advance_sites(now);
        assert_eq!(
            host.status_text(LOCAL)
                .unwrap()
                .contains("site-action open fault=Unavailable"),
            expired
        );
        // The on-time clear notice occupies one of the four local notification slots.
        for _ in 0..3 {
            assert!(host.runtime.queue_named_message(LOCAL, "notice").unwrap());
        }
        assert_eq!(
            host.runtime.queue_named_message(LOCAL, "notice").unwrap(),
            expired
        );
        assert!(host.fixture_stop(now.now_ms));
    }
}

#[test]
fn site_commands_preserve_protection_and_reject_during_owner_handoff() {
    use rpt_advanced_core::site::{OutputRequest, SiteCommand};
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = bank_host_with(
        &[
            door(),
            (
                LOCAL,
                Kind::Alarm,
                "open",
                json!({"enabled":true,"source":"door","condition":"inactive","latched":true,"on_trip":["inhibit:on"],"on_clear":["inhibit:off"]}),
            ),
        ],
        false,
        500,
    );
    for now_ms in 10..14 {
        host.pump(RuntimeClock { now_ms, ..clock() }).unwrap();
    }
    assert!(
        host.site_command(LOCAL, SiteCommand::Inhibit(false), clock())
            .is_ok()
    );
    assert!(
        host.site_command(LOCAL, SiteCommand::AlarmReset("open".into()), clock())
            .is_err()
    );
    assert!(
        host.site_command(LOCAL, SiteCommand::AlarmAcknowledge("open".into()), clock())
            .is_ok()
    );
    host.site_command(
        LOCAL,
        SiteCommand::Output {
            name: "relay".into(),
            request: OutputRequest::Off,
        },
        clock(),
    )
    .unwrap();
    host.poll_sites(14);
    assert_eq!(BANK.lock().unwrap().high, 0);
    let snapshot = host.runtime.node(LOCAL).unwrap().site().snapshot(14);
    assert!(snapshot.transmit_inhibited);
    assert!(snapshot.alarms["open"].active && snapshot.alarms["open"].acknowledged);
    assert!(
        host.site_command("missing", SiteCommand::Inhibit(false), clock())
            .is_err()
    );
    assert!(
        host.site_command(
            LOCAL,
            SiteCommand::Output {
                name: "ptt".into(),
                request: OutputRequest::On,
            },
            clock()
        )
        .is_err()
    );
    let _ = host.site_shutdown(15);
    assert!(
        host.site_command(LOCAL, SiteCommand::Inhibit(false), clock())
            .is_err()
    );
    for now in 16..24 {
        if host.stop(now) {
            break;
        }
    }
    assert!(host.fixture_stop(24));
}

#[test]
fn a_delayed_rf_output_command_requires_a_current_operator_grant() {
    use crate::host::tests::commands::at;
    use rpt_advanced_core::{
        runtime::dtmf::{DigitEvent, DigitOutcome},
        site::{OutputRequest, SiteCommand},
    };

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let rows = [(
        LOCAL,
        Kind::Command,
        "",
        json!({"mappings":{"relay_off":{
            "command":"AB","action":"set_output","name":"relay","state":"off","protected":true
        }}}),
    )];
    let mut host = bank_host_with(&rows, false, 500);
    let relay = |host: &mut Host, now| {
        host.runtime
            .node(LOCAL)
            .unwrap()
            .site()
            .snapshot(now)
            .outputs["relay"]
    };
    // The native bank has acknowledged startup. Publish its availability to the
    // logical controller before attempting either receiver command.
    host.advance_sites(at(2));
    assert!(!relay(&mut host, 2).fault);
    let hash =
        "$argon2id$v=19$m=1024,t=2,p=1$Zml4dHVyZTE$B1VnpG+RsPUNLprBqRc964o5W2vBdnP8VyhbqpcwHyE";
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .configure_admin(hash, hash, 100);
    let command = |host: &mut Host, digits: &str, now_ms| {
        let Some(DigitOutcome::Mapped(input)) = digits.chars().find_map(|digit| {
            host.runtime
                .digit(LOCAL, DigitEvent::Digit { digit, now_ms })
        }) else {
            panic!("expected a complete local receiver command");
        };
        host.runtime
            .dispatch_mapping(LOCAL, input, at(now_ms))
            .unwrap()
    };

    command(&mut host, "*8001234#", 10);
    let stale = command(&mut host, "AB#", 11);
    let LinkEffect::SiteCommand(
        SiteCommand::Output {
            name,
            request: OutputRequest::Off,
        },
        permit,
    ) = &stale
    else {
        panic!("expected a protected relay-off command");
    };
    assert_eq!(name, "relay");
    assert!(permit.current(Some(11)));
    assert!(!permit.current(Some(110)));
    assert_eq!(
        host.immediate(LOCAL, stale, at(110)),
        Err(RuntimeError::Rejected)
    );
    host.advance_sites(at(110));
    let unchanged = relay(&mut host, 110);
    assert!(unchanged.requested_on && !unchanged.fault);
    assert_eq!(BANK.lock().unwrap().high, 0x40);

    command(&mut host, "*8001234#", 111);
    let current = command(&mut host, "AB#", 112);
    assert!(matches!(&current, LinkEffect::SiteCommand(_, permit) if permit.current(Some(112))));
    host.immediate(LOCAL, current, at(112)).unwrap();
    host.poll_sites(112);
    assert!(!relay(&mut host, 112).requested_on);
    assert_eq!(BANK.lock().unwrap().high, 0);
    assert!(host.fixture_stop(113));
}

#[test]
fn site_host_status_separates_requested_submitted_and_unavailable_readback() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _hardware = crate::site::backends::endpoint::tests::physical_fixture();
    let mut host = bank_host_with(
        &[
            door(),
            (
                LOCAL,
                Kind::Sensor,
                "battery",
                json!({"enabled":true,"source":{"type":"hwmon","device":"fixture","channel":"in1_input"}}),
            ),
        ],
        false,
        500,
    );
    // Reproduce loss of the external acquisition while retaining the radio bank.
    drop(std::mem::take(&mut host.site_acquisition));
    host.pump(RuntimeClock {
        now_ms: 10,
        ..clock()
    })
    .unwrap();
    host.epoch = Instant::now() - std::time::Duration::from_secs(6);
    let text = host.status_text(LOCAL).unwrap();
    assert!(text.contains("site transmit-inhibited=false"), "{text}");
    assert!(
        text.contains("input door value=Some(false) quality=Valid age-ms=Some("),
        "{text}"
    );
    assert!(
        text.contains("sensor battery value=None quality=Unavailable"),
        "{text}"
    );
    assert!(text.contains("output relay requested-on=true"), "{text}");
    assert!(text.contains("submitted=Some((1.0,"), "{text}");
    assert!(text.contains("readback=unavailable"), "{text}");
    #[cfg(target_os = "linux")]
    {
        let snapshot = host.runtime.site_controller(LOCAL).unwrap().snapshot(6000);
        assert_eq!(
            Host::equipment_observation(Kind::Output, "relay", &snapshot, || None).unwrap()["requested_on"],
            true
        );
        assert!(
            Host::equipment_observation(Kind::Device, "relay", &snapshot, || {
                panic!("a device resource cannot request an output observation")
            })
            .is_none()
        );
    }
    for now in 6000..6008 {
        if host.stop(now) {
            break;
        }
    }
    assert!(host.fixture_stop(6008));
}

#[test]
fn shared_site_status_preserves_input_permissions_polarity_and_actuator_owner() {
    use rpt_advanced_core::{config::resources::PortKey, site::SiteCommand};
    use std::collections::BTreeMap;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let site = ResourceScope::Site(station::SITE.parse().unwrap());
    let allowed = ResourceScope::Port(LOCAL.parse().unwrap());
    let denied = ResourceScope::Port(SECOND_LOCAL.parse().unwrap());
    let (_, _, _, mut contact) = door();
    contact["deny_ports"] = json!(["2000"]);
    let (_, _, _, mut spare) = door();
    spare["enabled"] = json!(false);
    let (_, _, _, mut relay) = pin(Kind::Output, "relay", 7);
    relay["startup_state"] = json!("on");
    let config = station::prepare(
        &[
            (LOCAL, "1000", json!({})),
            (SECOND_LOCAL, "2000", json!({})),
        ],
        &[
            (LOCAL, Kind::Interface, "", bridge_interface("3-1")),
            (SECOND_LOCAL, Kind::Interface, "", bridge_interface("3-2")),
            (station::SITE, Kind::Input, "door", contact),
            (station::SITE, Kind::Input, "spare-contact", spare),
            (LOCAL, Kind::Input, "door", json!({"active_level":"low"})),
            (station::SITE, Kind::Output, "relay", relay),
            (
                station::SITE,
                Kind::Alarm,
                "open",
                json!({"enabled":true,"source":"door","condition":"inactive"}),
            ),
            (
                station::SITE,
                Kind::Alarm,
                "bypass",
                json!({"enabled":true,"source":"door","condition":"inactive"}),
            ),
            (
                LOCAL,
                Kind::Alarm,
                "bypass",
                json!({"condition":"unavailable"}),
            ),
            (
                station::SITE,
                Kind::Fan,
                "cooling",
                json!({"enabled":true,"output":"relay","mode":"ptt"}),
            ),
            (
                station::SITE,
                Kind::Fan,
                "standby-cooling",
                json!({"enabled":false,"output":"relay"}),
            ),
        ],
    );
    let binding = |scope, kind, name| {
        config
            .runtime()
            .registry
            .named_binding(scope, kind, &PortKey::new(name))
            .unwrap()
            .id
    };
    let site_door = binding(site, Kind::Input, "door");
    let spare = binding(site, Kind::Input, "spare-contact");
    let port_door = binding(allowed, Kind::Input, "door");
    let relay = binding(site, Kind::Output, "relay");
    let alarm = binding(site, Kind::Alarm, "open");
    let fan = binding(site, Kind::Fan, "cooling");
    let disabled_fan = binding(site, Kind::Fan, "standby-cooling");
    let site_bypass = binding(site, Kind::Alarm, "bypass");
    let port_bypass = binding(allowed, Kind::Alarm, "bypass");
    for scope in [allowed, denied] {
        let key = (Kind::Fan, PortKey::new("standby-cooling"));
        assert_eq!(
            config.runtime().scopes[&scope].equipment.effective[&key]
                .0
                .id,
            disabled_fan
        );
    }
    let mut host = bank_host_with_publish(config, bank_publish);
    let owners = BTreeMap::from(
        [LOCAL, SECOND_LOCAL]
            .map(|local| (local.parse().unwrap(), host.handoff_owner(local).unwrap())),
    );
    host.advance_sites(clock());
    host.site_command(
        LOCAL,
        SiteCommand::Fan {
            name: "cooling".into(),
            duty: Some(1.0),
        },
        clock(),
    )
    .unwrap();
    host.poll_sites(11);
    host.poll_sites(12);
    let status = host
        .live_domain(
            &owners,
            RuntimeClock {
                now_ms: 12,
                ..clock()
            },
        )
        .unwrap();
    let site_contact = &status.resources[&(site, site_door)];
    let port_contact = &status.resources[&(allowed, port_door)];
    assert_eq!(site_contact["value"], json!(false));
    assert_eq!(port_contact["value"], json!(true));
    assert_eq!(site_contact["quality"], "valid");
    assert_eq!(port_contact["quality"], "valid");
    assert!(site_contact["observed_at_ms"].is_number());
    assert_eq!(
        site_contact["observed_at_ms"],
        port_contact["observed_at_ms"]
    );
    assert!(!status.resources.contains_key(&(denied, site_door)));
    for scope in [site, allowed, denied] {
        let contact = &status.resources[&(scope, spare)];
        assert_eq!(contact["key"], "spare-contact");
        assert_eq!(contact["quality"], "unavailable");
        assert_eq!(contact.get("value"), Some(&Value::Null));
        assert_eq!(contact.get("observed_at_ms"), Some(&Value::Null));
    }

    for resource in [relay, alarm, fan] {
        assert_eq!(
            status.resources[&(site, resource)],
            status.resources[&(allowed, resource)]
        );
    }
    assert_eq!(status.resources[&(allowed, alarm)]["active"], true);
    assert_eq!(
        status.resources[&(allowed, fan)]["requested_duty"],
        json!(1.0)
    );
    assert_eq!(
        status.resources[&(allowed, relay)]["submitted"]["level"],
        json!(1.0)
    );
    assert!(status.resources[&(allowed, relay)]["readback"].is_null());
    let text = host.status_text(LOCAL).unwrap();
    for observation in [
        "alarm open active=true",
        "fan cooling requested-duty=1",
        "output relay requested-on=",
    ] {
        assert!(text.contains(observation), "{observation}: {text}");
    }
    assert!(!text.contains("fan standby-cooling"), "{text}");
    for scope in [site, allowed, denied] {
        assert!(!status.resources.contains_key(&(scope, disabled_fan)));
    }
    assert_eq!(status.resources[&(site, site_bypass)]["active"], true);
    assert_eq!(status.resources[&(allowed, port_bypass)]["active"], false);
    assert_eq!(status.resources[&(denied, site_bypass)]["active"], true);
    assert!(!status.resources.contains_key(&(allowed, site_bypass)));

    let next = RuntimeClock {
        now_ms: 13,
        ..clock()
    };
    host.site_command(
        station::SITE,
        SiteCommand::AlarmAcknowledge("bypass".into()),
        next,
    )
    .unwrap();
    let updated = host.live_domain(&owners, next).unwrap();
    assert_eq!(
        updated.resources[&(site, site_bypass)]["acknowledged"],
        true
    );
    assert_eq!(
        updated.resources[&(denied, site_bypass)]["acknowledged"],
        true
    );
    assert_eq!(
        updated.resources[&(allowed, port_bypass)]["acknowledged"],
        false
    );
    let inherited = host.status_text(SECOND_LOCAL).unwrap();
    assert!(
        inherited.contains("alarm bypass active=true acknowledged=true"),
        "{inherited}"
    );
    let overridden = host.status_text(LOCAL).unwrap();
    assert!(
        overridden.contains("alarm bypass active=false acknowledged=false"),
        "{overridden}"
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn shared_alarm_reports_its_announcement_fault_until_reconfigured() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let configuration = |trip_message: &str| {
        let (_, _, _, contact) = door();
        let (_, _, _, message) = notice();
        bank_config(
            &[
                (station::SITE, Kind::Input, "door", contact),
                (station::SITE, Kind::Message, "notice", message),
                (
                    station::SITE,
                    Kind::Alarm,
                    "open",
                    json!({"enabled":true,"source":"door","condition":"inactive","trip_message":trip_message}),
                ),
            ],
            false,
            500,
        )
    };
    let mut host = bank_host_with_publish(configuration("notice"), bank_publish);
    host.advance_sites(clock());
    let active = "alarm open active=true";
    let fault = "site-action open fault=Unavailable";
    let site = host.status_text(station::SITE).unwrap();
    let port = host.status_text(LOCAL).unwrap();
    assert!(site.contains(active) && site.contains(fault), "{site}");
    assert!(port.contains(active) && !port.contains(fault), "{port}");

    host.fixture_reload(configuration(""), clock()).unwrap();
    host.advance_sites(clock());
    let site = host.status_text(station::SITE).unwrap();
    let port = host.status_text(LOCAL).unwrap();
    assert!(site.contains(active) && !site.contains(fault), "{site}");
    assert!(port.contains(active) && !port.contains(fault), "{port}");
    assert!(host.fixture_stop(20));
}

#[test]
fn a_denied_port_cannot_change_the_shared_outputs_last_successful_value() {
    use rpt_advanced_core::{
        config::resources::PortKey,
        site::{OutputRequest, SiteCommand, SiteError},
    };

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let site = ResourceScope::Site(station::SITE.parse().unwrap());
    let allowed = ResourceScope::Port(LOCAL.parse().unwrap());
    let denied = ResourceScope::Port(SECOND_LOCAL.parse().unwrap());
    let (_, _, _, mut relay) = pin(Kind::Output, "relay", 7);
    relay["startup_state"] = json!("on");
    relay["deny_ports"] = json!(["2000"]);
    let config = station::prepare(
        &[
            (LOCAL, "1000", json!({})),
            (SECOND_LOCAL, "2000", json!({})),
        ],
        &[
            (LOCAL, Kind::Interface, "", bridge_interface("3-1")),
            (SECOND_LOCAL, Kind::Interface, "", bridge_interface("3-2")),
            (station::SITE, Kind::Output, "relay", relay),
        ],
    );
    let relay = config
        .runtime()
        .registry
        .named_binding(site, Kind::Output, &PortKey::new("relay"))
        .unwrap()
        .id;
    let mut host = bank_host_with_publish(config, bank_publish);
    let owners = [LOCAL, SECOND_LOCAL]
        .into_iter()
        .map(|local| (local.parse().unwrap(), host.handoff_owner(local).unwrap()))
        .collect();
    let output = |request| SiteCommand::Output {
        name: "relay".into(),
        request,
    };
    let tick = |now_ms| RuntimeClock { now_ms, ..clock() };

    assert_eq!(
        host.site_command(LOCAL, output(OutputRequest::Off), tick(2)),
        Err(SiteError::Unavailable)
    );
    host.advance_sites(tick(3));
    assert!(
        !host
            .runtime
            .site_controller(station::SITE)
            .unwrap()
            .snapshot(3)
            .outputs["relay"]
            .fault
    );
    host.site_command(LOCAL, output(OutputRequest::Off), tick(4))
        .unwrap();
    host.poll_sites(5);
    host.poll_sites(6);
    assert_eq!(BANK.lock().unwrap().high, 0);
    host.site_command(station::SITE, output(OutputRequest::On), tick(8))
        .unwrap();
    host.poll_sites(9);
    host.poll_sites(10);
    let writes = BANK.lock().unwrap().writes.clone();
    assert_eq!(BANK.lock().unwrap().high, 0x40);
    let unknown = "ddddddbf-0000-44b0-836a-1ca346d66290";
    assert!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .registry
            .by_id(unknown.parse().unwrap())
            .is_none()
    );
    for caller in [SECOND_LOCAL, "unresolved-port", unknown] {
        assert_eq!(
            host.site_command(caller, output(OutputRequest::Off), tick(12)),
            Err(SiteError::Unavailable),
            "{caller}"
        );
    }
    host.poll_sites(13);
    host.poll_sites(14);
    assert_eq!(BANK.lock().unwrap().writes, writes);

    let status = host.live_domain(&owners, tick(14)).unwrap();
    for viewer in [allowed, denied] {
        assert_eq!(
            status.resources[&(site, relay)],
            status.resources[&(viewer, relay)]
        );
    }
    assert_eq!(
        status.resources[&(site, relay)]["requested_on"],
        json!(true)
    );
    assert_eq!(
        status.resources[&(site, relay)]["submitted"]["level"],
        json!(1.0)
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn an_allowed_fan_request_cannot_write_a_second_fans_restricted_output() {
    use rpt_advanced_core::site::{SiteCommand, SiteError};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut interface = bridge_interface("3-1");
    interface["gpio"]["pins"]["8"] = json!("out0");
    let (_, _, _, mut restricted) = pin(Kind::Output, "restricted-relay", 7);
    restricted["startup_state"] = json!("on");
    restricted["deny_ports"] = json!(["1000"]);
    let (_, _, _, allowed) = pin(Kind::Output, "allowed-relay", 8);
    let config = station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (LOCAL, Kind::Interface, "", interface),
            (station::SITE, Kind::Output, "restricted-relay", restricted),
            (station::SITE, Kind::Output, "allowed-relay", allowed),
            (
                station::SITE,
                Kind::Fan,
                "restricted-fan",
                json!({"enabled":true,"mode":"ptt","output":"restricted-relay"}),
            ),
            (
                station::SITE,
                Kind::Fan,
                "allowed-fan",
                json!({"enabled":true,"mode":"ptt","output":"allowed-relay"}),
            ),
        ],
    );
    let mut host = bank_host_with_publish(config, bank_publish);
    let before = BANK.lock().unwrap().writes.len();
    // The first command evaluates both site fans. This port can operate only one output.
    assert_eq!(
        host.site_command(
            LOCAL,
            SiteCommand::Fan {
                name: "allowed-fan".into(),
                duty: Some(1.0),
            },
            clock(),
        ),
        Err(SiteError::Unavailable)
    );
    host.poll_sites(11);
    host.poll_sites(12);
    assert_eq!(BANK.lock().unwrap().writes[before..], [(0xc0, 0xc0)]);
    let status = host.status_text(station::SITE).unwrap();
    assert!(
        status.contains("site-action restricted-fan fault=Unavailable"),
        "{status}"
    );
    assert!(!status.contains("site-action allowed-fan"), "{status}");
    assert!(host.fixture_stop(20));
}

#[test]
fn site_host_shutdown_acknowledges_safe_release_before_destroying_radio() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = bank_host();
    let drops = crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed);
    for now in 2..8 {
        if host.stop(now) {
            break;
        }
        assert_eq!(
            crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed),
            drops
        );
    }
    assert!(host.fixture_stop(8));
    assert_eq!(
        BANK.lock().unwrap().writes,
        [(0x40, 0x40), (0x40, 0), (0, 0)]
    );
}

#[test]
fn site_host_reload_release_then_abort_restores_live_demand_without_reopening() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = bank_host();
    let revision = host.runtime.revision();
    let backends = Arc::new(crate::site::backends::SiteBackends::load_scopes([]).unwrap());
    let mut candidate = Some(
        Acquisition::prepare_reload(
            &Default::default(),
            backends,
            host.epoch,
            host.site_acquisition.keys(),
        )
        .unwrap(),
    );
    let mut radio = Some(RadioSite::default());
    let drops = crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        host.begin_site_reload(
            revision + 1,
            &mut candidate,
            &mut radio,
            &Default::default()
        ),
        Err(RuntimeError::Rejected)
    );
    assert!(candidate.is_some() && radio.is_some());
    assert_eq!(
        host.begin_site_reload(revision, &mut None, &mut radio, &Default::default()),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(
        host.begin_site_reload(revision, &mut candidate, &mut None, &Default::default()),
        Err(RuntimeError::Rejected)
    );
    let busy = Acquisition::prepare_reload(
        &Default::default(),
        Arc::new(crate::site::backends::SiteBackends::load_scopes([]).unwrap()),
        host.epoch,
        host.site_acquisition.keys(),
    )
    .unwrap();
    assert!(
        host.site_acquisition
            .begin(busy, &Default::default())
            .is_ok()
    );
    assert_eq!(
        host.begin_site_reload(revision, &mut candidate, &mut radio, &Default::default()),
        Err(RuntimeError::Busy)
    );
    assert!(candidate.is_some() && radio.is_some());
    drop(host.site_acquisition.abort());
    host.begin_site_reload(revision, &mut candidate, &mut radio, &Default::default())
        .unwrap();
    assert_eq!(
        host.begin_site_reload(revision, &mut candidate, &mut radio, &Default::default()),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(host.site_shutdown(2), Err(RuntimeError::Busy));
    let mut ready = false;
    for now in 2..8 {
        ready = host.site_barrier(now).unwrap();
        if ready {
            break;
        }
    }
    assert!(ready);
    assert_eq!(
        BANK.lock().unwrap().writes,
        [(0x40, 0x40), (0x40, 0), (0, 0)]
    );
    drop(host.abort_sites());
    host.poll_sites(10);
    host.poll_sites(11);
    assert_eq!(BANK.lock().unwrap().high, 0x40);
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed),
        drops
    );
    for now in 12..18 {
        if host.stop(now) {
            break;
        }
    }
    assert!(host.fixture_stop(18));
}

#[test]
fn site_host_fan_reports_delivery_failure_and_recovery_only_for_its_node() {
    use rpt_advanced_core::site::SiteCommand;
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = bank_host_with(
        &[(
            LOCAL,
            Kind::Fan,
            "cooling",
            json!({"enabled":true,"output":"relay","mode":"ptt","timing":{"run_on_ms":0}}),
        )],
        true,
        500,
    );
    host.advance_sites(clock());
    for (duty, expected, fault) in [
        (Some(1.0), 0x40, false),
        (None, 0, false),
        (Some(0.5), 0, true),
        (Some(1.0), 0x40, false),
        (Some(0.5), 0x40, true),
    ] {
        let applied = host.site_command(
            LOCAL,
            SiteCommand::Fan {
                name: "cooling".into(),
                duty,
            },
            clock(),
        );
        assert_eq!(
            applied,
            if fault {
                Err(rpt_advanced_core::site::SiteError::Unavailable)
            } else {
                Ok(())
            }
        );
        host.poll_sites(1);
        host.poll_sites(2);
        let text = host.status_text(LOCAL).unwrap();
        assert!(text.contains("fan cooling requested-duty="), "{text}");
        assert_eq!(
            text.contains("site-action cooling fault=Unavailable"),
            fault,
            "{text}"
        );
        assert!(
            !host
                .status_text(SECOND_LOCAL)
                .unwrap()
                .contains("site-action cooling")
        );
        assert_eq!(BANK.lock().unwrap().high, expected);
    }

    // Removing the faulted port releases its relay and leaves the other radio published.
    let survivor = station::prepare(
        &[(SECOND_LOCAL, "2000", json!({}))],
        &[(SECOND_LOCAL, Kind::Interface, "", bridge_interface("3-2"))],
    );
    let next = RuntimeClock {
        now_ms: 13,
        ..clock()
    };
    host.fixture_reload(survivor, next).unwrap();
    {
        let bank = BANK.lock().unwrap();
        assert_eq!((bank.mask, bank.high), (0, 0));
    }

    host.advance_sites(next);
    assert_eq!(host.status_text(LOCAL), Err(RuntimeError::MissingNode));
    let owner = host.handoff_owner(SECOND_LOCAL).unwrap();
    let port = SECOND_LOCAL.parse().unwrap();
    let status = host.live_domain(&[(port, owner)].into(), next).unwrap();
    assert_eq!(status.ports.len(), 1);
    assert!(status.ports.contains_key(&port));
    assert!(status.resources.is_empty());
    for now in 14..23 {
        if host.stop(now) {
            break;
        }
    }
    assert!(host.fixture_stop(23));
}

#[test]
fn site_host_reports_unavailable_actions_and_preserves_compiled_notices() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _hardware = crate::site::backends::endpoint::tests::physical_fixture();
    let mut host = bank_host_with(
        &[
            door(),
            (
                LOCAL,
                Kind::Output,
                "external",
                json!({"enabled":true,"source":{"type":"gpiod","device":"fixture","line":"7"}}),
            ),
            (
                LOCAL,
                Kind::Alarm,
                "open",
                json!({"enabled":true,"source":"door","condition":"inactive","on_trip":["output:external:on","macro:stop"],"trip_message":"notice"}),
            ),
            (
                LOCAL,
                Kind::Macro,
                "stop",
                json!({"actions":[{"action":"disconnect_all"}]}),
            ),
            notice(),
        ],
        false,
        500,
    );
    drop(std::mem::take(&mut host.site_acquisition));
    let mut settings = host.runtime.modular_configuration().unwrap().scopes
        [&ResourceScope::Port(LOCAL.parse().unwrap())]
        .equipment
        .settings
        .clone();
    // The compiled notice belongs to the active graph. A late mutable equipment
    // label cannot re-resolve or replace that graph's existing alarm notice.
    settings.alarms[0].trip_message = "missing".into();
    host.runtime
        .node(LOCAL)
        .unwrap()
        .site()
        .reconfigure(settings);
    host.advance_sites(clock());
    let text = host.status_text(LOCAL).unwrap();
    for expected in [
        "alarm open active=true",
        "site-action external fault=Unavailable",
        "site-action alarm:open fault=Unavailable",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(!text.contains("site-action stop"), "{text}");
    assert!(!text.contains("site-action missing"), "{text}");
    assert!(host.take_site_links().is_empty());
    for now in 3..12 {
        if host.stop(now) {
            break;
        }
    }
    assert!(host.fixture_stop(12));
}

#[test]
fn site_host_basis_fences_only_removed_disabled_or_replaced_radios() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = bank_host();
    let next = |enabled: bool, device: &str, radio: Value| {
        station::prepare(
            &[(LOCAL, "1000", json!({"enabled": enabled}))],
            &[
                (LOCAL, Kind::Interface, "", bridge_interface(device)),
                (LOCAL, Kind::Radio, "", radio),
            ],
        )
    };
    for (next, replaced) in [
        (next(true, "3-1", json!({})), false),
        (station::prepare(&[], &[]), true),
        (next(false, "3-1", json!({})), true),
        (next(true, "3-3", json!({})), true),
        (next(true, "3-1", json!({"duplex_mode":"full"})), true),
    ] {
        let ticket = host.stage_radio_plans(next.runtime()).unwrap();
        let basis = host.modular_site_basis(&ticket).unwrap();
        assert_eq!(basis.revision, host.runtime.revision());
        assert_eq!(basis.replaced.contains(LOCAL), replaced);
        assert!(basis.known.is_empty());
    }
    assert_eq!(host.commit_sites(), Ok(()));
    let _ = host.site_shutdown(2);
    host.advance_sites(clock());
    assert_eq!(host.commit_sites(), Ok(()));
    for now in 3..12 {
        if host.stop(now) {
            break;
        }
    }
    assert!(host.fixture_stop(12));
}

#[test]
fn site_host_failed_safe_write_blocks_reload_and_preserves_the_live_owner() {
    static FAIL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    unsafe extern "C" fn publish(
        context: *mut c_void,
        radio: *mut c_void,
        bank: u32,
        value: *const abi::UrpAstSiteRequest,
    ) -> i32 {
        if FAIL.load(std::sync::atomic::Ordering::Relaxed) {
            -1
        } else {
            unsafe { bank_publish(context, radio, bank, value) }
        }
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    FAIL.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut host = bank_host_with_publish(bank_config(&[], false, 500), publish);
    let backends = Arc::new(crate::site::backends::SiteBackends::load_scopes([]).unwrap());
    let mut candidate = Some(
        Acquisition::prepare_reload(
            &Default::default(),
            backends,
            host.epoch,
            host.site_acquisition.keys(),
        )
        .unwrap(),
    );
    let mut radio = Some(RadioSite::default());
    host.begin_site_reload(
        host.runtime.revision(),
        &mut candidate,
        &mut radio,
        &Default::default(),
    )
    .unwrap();
    assert_eq!(host.site_barrier(2), Err(RuntimeError::Device));
    assert_eq!(BANK.lock().unwrap().high, 0x40);
    drop(host.abort_sites());
    FAIL.store(false, std::sync::atomic::Ordering::Relaxed);
    for now in 3..12 {
        if host.stop(now) {
            break;
        }
    }
    assert!(host.fixture_stop(12));
}

#[test]
fn site_host_reload_keeps_unchanged_output_timers_and_alarm_protection_running() {
    use rpt_advanced_core::site::{OutputRequest, SiteCommand};
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = bank_host_with(
        &[
            door(),
            (
                LOCAL,
                Kind::Alarm,
                "open",
                json!({"enabled":true,"source":"door","condition":"inactive","timing":{"trip_delay_ms":50},"on_trip":["inhibit:on"]}),
            ),
        ],
        false,
        20,
    );
    host.advance_sites(RuntimeClock {
        now_ms: 0,
        ..clock()
    });
    for request in [OutputRequest::Off, OutputRequest::Pulse] {
        host.site_command(
            LOCAL,
            SiteCommand::Output {
                name: "relay".into(),
                request,
            },
            RuntimeClock {
                now_ms: 0,
                ..clock()
            },
        )
        .unwrap();
    }
    let backends = Arc::new(crate::site::backends::SiteBackends::load_scopes([]).unwrap());
    let mut candidate = Some(
        Acquisition::prepare_reload(
            &Default::default(),
            backends,
            host.epoch,
            host.site_acquisition.keys(),
        )
        .unwrap(),
    );
    let mut radio = Some(
        RadioSite::prepare(
            &[(
                LOCAL.into(),
                host.runtime.modular_configuration().unwrap().acquisition
                    [&ResourceScope::Port(LOCAL.parse().unwrap())]
                    .clone(),
            )]
            .into_iter()
            .collect(),
        )
        .unwrap(),
    );
    host.begin_site_reload(
        host.runtime.revision(),
        &mut candidate,
        &mut radio,
        &Default::default(),
    )
    .unwrap();
    // Hold publication as though another physical owner has not acknowledged yet.
    host.advance_sites(RuntimeClock {
        now_ms: 100,
        ..clock()
    });
    host.poll_sites(101);
    let state = host.runtime.node(LOCAL).unwrap().site().snapshot(101);
    assert!(!state.outputs["relay"].requested_on);
    assert_eq!(state.outputs["relay"].pulse_deadline_ms, None);
    assert!(state.alarms["open"].active);
    assert!(state.transmit_inhibited);
    assert_eq!(BANK.lock().unwrap().high, 0);
    drop(host.abort_sites());
    for now in 102..110 {
        if host.stop(now) {
            break;
        }
    }
    assert!(host.fixture_stop(110));
}

unsafe extern "C" fn observation(
    context: *mut c_void,
    handle: *mut c_void,
    bank: u32,
    output: *mut abi::UrpAstSiteSnapshot,
) -> i32 {
    // SAFETY: both fixtures retain the expected station name and live radio handle.
    let owner = unsafe { std::ffi::CStr::from_ptr(context.cast()) }
        .to_str()
        .unwrap();
    assert_eq!(unsafe { crate::fixture::radio_name(handle) }, owner);
    assert_eq!(bank, 0);
    unsafe {
        (*output).generation = 7;
        (*output).input_mask = 0x80;
        (*output).input_high_mask = 0x80;
        (*output).input_quality = 1;
        (*output).observed_at_ms = 950;
        (*output).observed_at_valid = 1;
        (*output).snapshot_at_ms = 1000;
    }
    0
}

#[test]
fn site_host_publishes_site_replacement_with_runtime_before_post_reload_polling() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for notification_error in [false, true] {
        let mut host = bank_host();
        let backends = Arc::new(crate::site::backends::SiteBackends::load_scopes([]).unwrap());
        let mut candidate = Some(
            Acquisition::prepare_reload(
                &Default::default(),
                backends,
                host.epoch,
                host.site_acquisition.keys(),
            )
            .unwrap(),
        );
        let mut radio = Some(RadioSite::default());
        host.begin_site_reload(
            host.runtime.revision(),
            &mut candidate,
            &mut radio,
            &Default::default(),
        )
        .unwrap();
        for now in 2..8 {
            if host.site_barrier(now).unwrap() {
                break;
            }
        }
        let mut session = None;
        if notification_error {
            host.runtime.incoming(LOCAL, "2000", true).unwrap();
            host.runtime.incoming(LOCAL, "3000", true).unwrap();
            let (io, state) = peer(48000);
            let (_producer, outbound) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
            let (pending, control) =
                PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
            host.peers.push(PeerOwner {
                superseded: false,
                local: LOCAL.into(),
                remote: "2000".into(),
                mode: Mode::TRANSCEIVE,
                group: None,
                announced: true,
                control,
            });
            session = Some((pending, state));
        }
        let revision = host.runtime.revision();
        let next = station::prepare(
            &[(LOCAL, "1000", json!({}))],
            &[(LOCAL, Kind::Interface, "", bridge_interface("3-1"))],
        );
        let ticket = host.stage_radio_plans(next.runtime()).unwrap();
        host.prepare_core(&ticket, next.runtime().clone(), clock())
            .unwrap();
        let credentials = host
            .bind_core_credentials(&ticket, next.runtime(), Default::default())
            .unwrap();
        let mut result = host.begin_core_adoption(
            ticket,
            "post-site".into(),
            credentials,
            next.inputs().clone(),
            clock(),
        );
        let timeout = Instant::now() + std::time::Duration::from_secs(5);
        while matches!(result, Ok(false)) {
            assert!(Instant::now() < timeout);
            result = host.poll_reload(clock());
            std::thread::yield_now();
        }
        result.unwrap();
        if let Some((pending, state)) = &mut session {
            // A managed station only accepts D frames from its currently attached ingress.
            let reply = host.peers[0].control.reply_target();
            host.runtime
                .node(LOCAL)
                .unwrap()
                .links()
                .attach_ingress(PeerIdentity::from_operator("2000").unwrap(), reply)
                .unwrap();
            state
                .lock()
                .unwrap()
                .input
                .push_back(Input::Text(b"D 3000 4000 11 9"));
            pending.step(clock().now_ms).unwrap();
        }
        let result = host.pump(clock());
        assert_eq!(
            result,
            if notification_error {
                Err(RuntimeError::Rejected)
            } else {
                Ok(())
            }
        );
        assert!(host.runtime.revision() > revision);
        host.poll_sites(12);
        let removed = host.site_radio.output_status(LOCAL, "relay").is_none();
        drop(host.abort_sites());
        for now in 13..20 {
            if host.stop(now) {
                break;
            }
        }
        assert!(host.fixture_stop(20));
        assert!(
            removed,
            "published configuration must not retain the removed site binding"
        );
        drop(session);
    }
}

#[test]
fn site_engine_shutdown_drives_safe_barriers_before_stopping_radio() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let api = unsafe { &*crate::lifecycle::rptadv_product_descriptor_v1() };
    assert_eq!(unsafe { api.stop.unwrap()() }, 0);
    *BANK.lock().unwrap() = BankFixture {
        generation: 7,
        mask: 0,
        high: 0,
        input_high: 0,
        observed_at_ms: 0,
        writes: Vec::new(),
    };
    let mut table = unsafe { crate::fixture::host_descriptor().read() };
    table.context = ptr::without_provenance_mut(1);
    table.radio_site_snapshot = Some(bank_snapshot);
    table.radio_site_bind = Some(bank_bind);
    table.radio_site_publish = Some(bank_publish);
    // SAFETY: the immutable leaked table and static control provider outlive all Engine calls.
    let engine = unsafe {
        crate::lifecycle::tests::fixture_engine(
            bank_config(&[], false, 500),
            Box::leak(Box::new(table)),
            crate::fixture::control_descriptor(),
        )
    }
    .unwrap();
    drop(engine);
    let (engine, call) = crate::lifecycle::selected().unwrap();
    engine
        .run(|host| {
            host.poll_sites(1);
            host.poll_sites(2);
            Ok(())
        })
        .unwrap();
    drop(call);
    let stopped = unsafe { api.stop.unwrap()() };
    // Clean the real fixture even while the missing lifecycle drive is under test.
    for _ in 0..5 {
        if unsafe { api.stop.unwrap()() } == 0 {
            break;
        }
    }
    assert_eq!(stopped, 0);
    assert_eq!(
        BANK.lock().unwrap().writes,
        [(0x40, 0x40), (0x40, 0), (0, 0)]
    );
}

#[test]
fn site_host_polls_configured_owner_without_a_second_radio_reservation() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut table = unsafe { crate::fixture::host_descriptor().read() };
    table.context = c"bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
        .as_ptr()
        .cast_mut()
        .cast();
    table.radio_site_snapshot = Some(observation);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let config = station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (LOCAL, Kind::Interface, "", bridge_interface("3-1")),
            (
                LOCAL,
                Kind::Input,
                "door",
                json!({"enabled":true,"active_level":"low","source":{"type":"interface","node":"1000","property":"/gpio/pins/8"}}),
            ),
        ],
    );
    let mut host = Host::fixture_start(config, media(), services, Instant::now(), clock()).unwrap();
    let drops = crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed);
    let values = host.poll_sites(2000);
    let input = &values[LOCAL].inputs["door"];
    assert_eq!(input.value, Some(false));
    assert_eq!(input.observed_at_ms, Some(1950));
    assert_eq!(input.quality, ReadingQuality::Valid);
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed),
        drops
    );
    assert!(host.fixture_stop(2100));
}

#[test]
fn round_one_host_merges_cached_sensor_calibration_quality_and_original_time() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut table = unsafe { crate::fixture::host_descriptor().read() };
    let identity = c"929e52be-6854-4c46-85f2-000000000002";
    let owner = identity.to_str().unwrap();
    table.context = identity.as_ptr().cast_mut().cast();
    table.radio_site_snapshot = Some(observation);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let config = station::prepare(
        &[(owner, "1000", json!({}))],
        &[
            (owner, Kind::Interface, "", bridge_interface("3-1")),
            (
                owner,
                Kind::Input,
                "door",
                json!({"enabled":true,"active_level":"low","source":{"type":"interface","node":"1000","property":"/gpio/pins/8"}}),
            ),
            (
                owner,
                Kind::Sensor,
                "sense",
                json!({"enabled":true,"source":{"type":"interface","node":"1000","property":"/gpio/pins/8"},"unit":"V","precision":1,"timing":{"poll_interval_ms":100,"stale_after_ms":5000},"calibration":{"mode":"two_point","input":{"low":0,"high":1},"value":{"low":5,"high":20}}}),
            ),
        ],
    );
    let sensor = config.runtime().scopes[&ResourceScope::Port(owner.parse().unwrap())]
        .equipment
        .settings
        .sensors[0]
        .clone();
    let mut state = rpt_advanced_core::site::SensorState::new(sensor);
    let mut host = Host::fixture_start(config, media(), services, Instant::now(), clock()).unwrap();
    let drops = crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed);
    let values = host.poll_sites(2000);
    let raw = &values[owner].sensors["sense"];
    assert_eq!(
        (raw.value, raw.quality, raw.observed_at_ms),
        (Some(1.0), ReadingQuality::Valid, Some(1950))
    );
    state.observe(raw.clone(), 2000);
    let first = state.snapshot(2000);
    assert_eq!(first.current.value, Some(20.0));
    assert_eq!(first.current.observed_at_ms, Some(1950));
    // The cached owner returns the same device snapshot on a later control tick.
    // Its last observation must keep its original time and expire at the original deadline.
    let again = host.poll_sites(2010);
    assert_eq!(again[owner].sensors["sense"].observed_at_ms, Some(1950));
    assert_eq!(again[owner].inputs["door"].observed_at_ms, Some(1950));
    state.observe(again[owner].sensors["sense"].clone(), 2010);
    assert_eq!(state.snapshot(2010), first);
    let expired = host.poll_sites(7000);
    state.observe(expired[owner].sensors["sense"].clone(), 7000);
    assert_eq!(state.snapshot(7000).current.quality, ReadingQuality::Stale);
    let input = &values[owner].inputs["door"];
    assert_eq!(input.value, Some(false));
    assert_eq!(input.observed_at_ms, Some(1950));
    assert_eq!(input.quality, ReadingQuality::Valid);
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed),
        drops
    );
    assert!(host.fixture_stop(7100));
}

#[test]
fn a_port_keeps_sampling_its_radio_after_site_acquisition_is_disabled() {
    use std::sync::atomic::Ordering;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let config = |enabled| {
        let (_, _, _, mut shared) = door();
        shared["enabled"] = json!(enabled);
        bank_config(
            &[
                (station::SITE, Kind::Input, "door", shared.clone()),
                (station::SITE, Kind::Sensor, "level", shared),
                (
                    LOCAL,
                    Kind::Input,
                    "door",
                    json!({"enabled":true,"active_level":"low"}),
                ),
                (LOCAL, Kind::Sensor, "level", json!({"enabled":true})),
            ],
            false,
            500,
        )
    };
    let mut host = bank_host_with_publish(config(true), bank_publish);
    let radio_counts = || {
        (
            crate::fixture::RADIO_OPENS.load(Ordering::Relaxed),
            crate::fixture::RADIO_DROPS.load(Ordering::Relaxed),
        )
    };
    let initial = radio_counts();
    let tick = |now_ms| RuntimeClock { now_ms, ..clock() };
    for (time, owner) in [(12, station::SITE), (24, LOCAL)] {
        if owner == LOCAL {
            host.fixture_reload(config(false), tick(20)).unwrap();
            assert_eq!(radio_counts(), initial);
        }
        {
            let mut bank = BANK.lock().unwrap();
            bank.input_high = 0x80;
            bank.observed_at_ms = time;
        }
        let physical = host.poll_sites(time);
        assert_eq!(physical[owner].inputs["door"].observed_at_ms, Some(time));
        assert_eq!(physical[owner].sensors["level"].observed_at_ms, Some(time));
        let other = if owner == LOCAL { station::SITE } else { LOCAL };
        assert!(
            physical
                .get(other)
                .is_none_or(|view| view.inputs.is_empty() && view.sensors.is_empty())
        );

        host.advance_sites(tick(time));
        let port = host.runtime.node(LOCAL).unwrap().site().snapshot(time);
        let input = &port.inputs["door"];
        assert_eq!(
            (input.value, input.quality, input.observed_at_ms),
            (Some(false), ReadingQuality::Valid, Some(time))
        );
        let sensor = &port.sensors["level"].current;
        assert_eq!(
            (sensor.value, sensor.quality, sensor.observed_at_ms),
            (Some(1.0), ReadingQuality::Valid, Some(time))
        );
    }
    assert!(host.fixture_stop(26));
}

#[test]
fn one_contact_trip_queues_a_notice_for_each_port_alarm() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (_, _, _, contact) = door();
    let (_, _, _, message) = notice();
    let alarm = |port, name| {
        (
            port,
            Kind::Alarm,
            name,
            json!({"enabled":true,"source":"door","condition":"inactive","trip_message":"notice"}),
        )
    };
    let mut host = bank_host_with(
        &[
            (station::SITE, Kind::Input, "door", contact),
            (station::SITE, Kind::Message, "notice", message),
            alarm(LOCAL, "open"),
            alarm(LOCAL, "security"),
            alarm(SECOND_LOCAL, "open"),
        ],
        true,
        500,
    );
    let now = clock();
    host.advance_sites(now);

    for (port, names) in [
        (LOCAL, &["open", "security"][..]),
        (SECOND_LOCAL, &["open"][..]),
    ] {
        let snapshot = host.runtime.node(port).unwrap().site().snapshot(now.now_ms);
        for &name in names {
            assert!(snapshot.alarms[name].active, "{port} {name}");
        }
        // Each trip notice already occupies one of this port's four notification slots.
        for _ in names.len()..4 {
            assert!(
                host.runtime.queue_named_message(port, "notice").unwrap(),
                "{port}"
            );
        }
        assert!(
            !host.runtime.queue_named_message(port, "notice").unwrap(),
            "{port}"
        );
    }
    assert!(host.fixture_stop(20));
}

#[test]
fn site_only_adoption_distinguishes_a_disabled_relay_from_an_unknown_output() {
    use rpt_advanced_core::{
        config::resources::PortKey,
        site::{OutputRequest, SiteCommand, SiteError},
    };
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = Host::management_only(
        media(),
        services(),
        Instant::now(),
        rpt_advanced_core::runtime::Runtime::idle(),
    )
    .unwrap();
    let initial = host.live_domain(&Default::default(), clock()).unwrap();
    assert!(initial.ports.is_empty());
    assert!(initial.resources.is_empty());
    let turn_on = || SiteCommand::Output {
        name: "relay".into(),
        request: OutputRequest::On,
    };
    assert_eq!(
        host.site_command(station::SITE, turn_on(), clock()),
        Err(SiteError::UnknownName)
    );

    let config = station::prepare(
        &[],
        &[(
            station::SITE,
            Kind::Output,
            "relay",
            json!({"enabled":false}),
        )],
    );
    let site = ResourceScope::Site(station::SITE.parse().unwrap());
    let relay = config
        .runtime()
        .registry
        .named_binding(site, Kind::Output, &PortKey::new("relay"))
        .unwrap()
        .id;
    host.fixture_reload(config, clock()).unwrap();
    assert_eq!(
        host.site_command(station::SITE, turn_on(), clock()),
        Err(SiteError::Unavailable)
    );
    let status = host.live_domain(&Default::default(), clock()).unwrap();
    assert!(status.ports.is_empty());
    let output = &status.resources[&(site, relay)];
    assert_eq!(output["requested_on"], false);
    assert_eq!(output["submission_quality"], "unavailable");
    assert_eq!(output.get("submitted"), Some(&Value::Null));

    let _hardware = crate::site::backends::endpoint::tests::physical_fixture();
    let enabled = station::prepare(
        &[],
        &[(
            station::SITE,
            Kind::Output,
            "relay",
            json!({"enabled":true,"source":{"type":"gpiod","device":"/dev/gpiochip0","line":"7"}}),
        )],
    );
    let relay = enabled
        .runtime()
        .registry
        .named_binding(site, Kind::Output, &PortKey::new("relay"))
        .unwrap()
        .id;
    let at = RuntimeClock {
        now_ms: 31,
        ..clock()
    };
    host.fixture_reload_with_site(
        enabled,
        at,
        Some(crate::site::backends::endpoint::tests::backends()),
    )
    .unwrap();
    let wait_for_output = |host: &mut Host, mut current: RuntimeClock, level: f64| {
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            host.advance_sites(current);
            let view = host.live_domain(&Default::default(), current).unwrap();
            let output = &view.resources[&(site, relay)];
            if output["submitted"]["level"].as_f64() == Some(level) {
                break (current, output.clone());
            }
            assert!(Instant::now() < deadline, "shared output did not settle");
            std::thread::sleep(std::time::Duration::from_millis(1));
            current.now_ms += 1;
        }
    };
    let (ready, _) = wait_for_output(&mut host, at, 0.0);
    host.site_command(station::SITE, turn_on(), ready).unwrap();
    let (applied_at, applied) = wait_for_output(&mut host, ready, 1.0);
    assert_eq!(applied["requested_on"], true);
    assert_eq!(applied["submission_quality"], "valid");
    assert_eq!(applied["readback"], Value::Null);
    assert!(host.fixture_stop(applied_at.now_ms + 1));
}

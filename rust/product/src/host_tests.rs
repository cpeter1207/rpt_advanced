use super::*;
use crate::fixture::station::{self, LOCAL, SECOND_LOCAL};
use crate::link::ring::InboundPolicy;
use crate::management::PreparedConfiguration;
use rpt_advanced_core::config::resources::candidate::ResourceKind as Kind;
use serde_json::{Value, json};
#[path = "host_command_review_tests.rs"]
pub(crate) mod commands;
#[path = "egress_load_tests.rs"]
mod egress_load;
#[path = "native_maintenance_host_tests.rs"]
mod native_maintenance;
#[path = "host_network_hub_tests.rs"]
mod network_hub;
#[path = "host_phone_tests.rs"]
mod phone;
#[path = "host_remote_tests.rs"]
mod remote;
#[path = "site_host_tests.rs"]
mod site;
use crate::{
    abi,
    link::session::tests::{Input, peer, peer_with_async},
};
use rpt_advanced_core::{
    command::{Command, LinkAction},
    runtime::dtmf::{DigitEvent, DigitOperation},
};
use std::{ffi::c_void, path::Path, ptr, sync::Barrier, time::Duration};

unsafe extern "C" fn reaper() {}
pub(super) fn media() -> NativeMediaPreparer {
    unsafe {
        NativeMediaPreparer::from_descriptors(
            rptadv_file_adapter::rptadv_file_adapter_descriptor().cast(),
            rptadv_speech_adapter::rptadv_speech_adapter_descriptor().cast(),
            Path::new("/usr/bin/ffmpeg"),
            Path::new("/usr/bin/piper"),
            1000,
            (reaper, reaper),
        )
    }
    .unwrap()
}
fn service_table() -> abi::rptadv_host_services_v11 {
    let mut table = unsafe { crate::fixture::host_descriptor().read() };
    table.context = ptr::without_provenance_mut(1);
    table.asl_provider = &crate::fixture::asl::PROVIDER;
    table
}
pub(super) fn services() -> HostServices {
    unsafe { HostServices::open(Box::leak(Box::new(service_table()))) }.unwrap()
}
pub(super) fn clock() -> RuntimeClock {
    RuntimeClock {
        now_ms: 10,
        wall_seconds: 0,
        wall_subsecond_ms: 0,
        civil: Some((
            rpt_advanced_core::schedule::CivilTime::new(
                2030,
                1,
                1,
                rpt_advanced_core::schedule::Weekday::Tuesday,
                9,
                7,
            )
            .unwrap(),
            3,
        )),
    }
}
fn stations(
    ports: &[(&str, &str, &str, Value)],
    extra: &[(&str, Kind, &str, Value)],
) -> PreparedConfiguration {
    let mut members = Vec::new();
    let mut metadata = Vec::new();
    for (local, wire, device, fields) in ports {
        metadata.push((*local, *wire, fields.clone()));
        for (kind, base) in [
            (
                Kind::Interface,
                json!({"audio":{"device_identifier":device}}),
            ),
            (Kind::Radio, json!({"duplex_mode":"full"})),
            (
                Kind::Allstarlink,
                json!({"enabled":true,"node_number":wire.parse::<u64>().unwrap(),
                "static_nodes":{"3":{"host":"127.0.0.1","port":4569,"source":"127.0.0.1"},"2000":{"host":"127.0.0.1","port":4569,"source":"127.0.0.1"}}}),
            ),
        ] {
            let mut fields = base.as_object().unwrap().clone();
            if let Some((_, _, _, overrides)) = extra
                .iter()
                .find(|(owner, k, _, _)| owner == local && *k == kind)
            {
                fields.extend(overrides.as_object().unwrap().clone());
            }
            members.push((*local, kind, "", Value::Object(fields)));
        }
    }
    members.extend(
        extra
            .iter()
            .filter(|(owner, k, _, _)| {
                !ports.iter().any(|(id, _, _, _)| id == owner)
                    || !matches!(k, Kind::Interface | Kind::Radio | Kind::Allstarlink)
            })
            .cloned(),
    );
    station::prepare(&metadata, &members)
}

fn configuration(device: &str, extra: &[(Kind, &str, Value)]) -> PreparedConfiguration {
    let resources: Vec<_> = extra
        .iter()
        .map(|(k, name, v)| (LOCAL, *k, *name, v.clone()))
        .collect();
    stations(&[(LOCAL, "1000", device, json!({}))], &resources)
}
fn echo_station(config: PreparedConfiguration, local: &str, media: NativeMediaPreparer) -> Host {
    use crate::management::native::AccountCredentials;
    use rpt_advanced_core::config::resources::profiles::credentials::CredentialSlot;
    let mut table = crate::link::session::tests::peer_table(true, true, true);
    table.asl_provider = &crate::fixture::asl::PROVIDER;
    table.context = ptr::without_provenance_mut(1);
    table.managed_echo_provider = &crate::fixture::echo::PROVIDER;
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let scope = rpt_advanced_core::config::resources::candidate::ResourceScope::Port(
        local.parse().unwrap(),
    );
    let owner = config
        .runtime()
        .registry
        .binding(scope, Kind::Echolink)
        .unwrap()
        .id;
    let version = "dddddddd-dddd-4ddd-8ddd-dddddddddddd".parse().unwrap();
    let credentials =
        AccountCredentials::fixture(&[(owner, CredentialSlot::Directory, version, b"fixture")]);
    Host::fixture_start_with_credentials(
        config,
        media,
        services,
        Instant::now(),
        clock(),
        None,
        credentials,
    )
    .unwrap()
}

fn echo_profile() -> Value {
    json!({"enabled":true,"callsign":"N0CALL-R","node_number":123456,"announcement":"callsign"})
}

fn echo_host() -> Host {
    echo_station(
        configuration(
            "usb",
            &[
                (Kind::Echolink, "", echo_profile()),
                (
                    Kind::TelemetrySettings,
                    "",
                    json!({"morse":{"timing":{"speed_wpm":100}}}),
                ),
            ],
        ),
        LOCAL,
        media(),
    )
}

fn asl_route(host: &Host, remote: &str, source: Option<&str>) -> Result<String, RuntimeError> {
    let selected = host.asl_account(LOCAL.parse().unwrap())?;
    let source = source.map(|s| s.parse().unwrap());
    let route = selected
        .directory
        .resolve(host.services, remote, source)
        .map_err(|_| RuntimeError::Rejected)?;
    route
        .destination(&selected.directory, remote, source)
        .map(str::to_owned)
        .ok_or(RuntimeError::Rejected)
}

fn play_message(host: &mut Host, name: &str) {
    let action = rpt_advanced_core::command_language::prepare_runtime_action(
        &json!({"action":"message","message":name,"destination":"local"}),
    )
    .unwrap();
    let (local, effect) = host
        .runtime
        .management_action(LOCAL.parse().unwrap(), "operator", &action, clock())
        .unwrap();
    host.immediate(&local, effect, clock()).unwrap();
}

fn mapped_host(mappings: Value) -> Host {
    Host::fixture_start(
        configuration("usb", &[(Kind::Command, "", json!({"mappings":mappings}))]),
        media(),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap()
}
pub(crate) fn host() -> Host {
    Host::fixture_start(
        configuration("usb", &[]),
        media(),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn a_phone_policy_edit_keeps_isolation_until_confirmation_and_reuses_the_confirmed_choice() {
    fn policy(host: &Host) -> &native::PhonePolicy {
        host.radio_preparation
            .active_plan(LOCAL)
            .unwrap()
            .phone
            .as_ref()
            .unwrap()
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let configured = |isolated| {
        configuration(
            "usb",
            &[(Kind::PhonePatch, "", json!({"isolate_peers":isolated}))],
        )
    };
    let mut host = Host::fixture_start(
        configured(true),
        media(),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let incumbent = policy(&host);
    assert!(incumbent.settings.isolate_peers && incumbent.hold_isolation);
    let original = Arc::clone(&incumbent.confirmed);
    assert!(original.load(Ordering::Acquire));

    let mut change = host
        .fixture_begin_reload(configured(false), clock())
        .unwrap();
    pump_until(&mut host, |host| !policy(host).settings.isolate_peers);
    let candidate = policy(&host);
    assert!(candidate.hold_isolation);
    let confirmation = Arc::clone(&candidate.confirmed);
    assert!(!Arc::ptr_eq(&original, &confirmation));
    assert!(!confirmation.load(Ordering::Acquire));
    pump_until(&mut host, |host| change.poll(host, clock()).unwrap());
    assert!(confirmation.load(Ordering::Acquire));

    let unchanged = configured(false);
    let ticket = host.stage_radio_plans(unchanged.runtime()).unwrap();
    let next = host
        .staged_radio(&ticket, LOCAL.parse().unwrap())
        .unwrap()
        .phone
        .as_ref()
        .unwrap();
    assert!(!next.settings.isolate_peers && !next.hold_isolation);
    assert!(Arc::ptr_eq(&confirmation, &next.confirmed));
    drop(ticket);
    assert!(host.fixture_stop(20));
}

#[cfg(target_os = "linux")]
#[test]
fn recovery_reuses_the_isolation_fence_after_a_lost_radio_confirmation() {
    use crate::{
        fixture,
        lifecycle::{SKIP_TICKER_THREAD, tests as lifecycle},
        management::{AdoptionOutcome, Runtime as _, native::NativeRuntime},
    };
    use std::sync::atomic::AtomicBool;

    static WAIT_FOR_RADIO: AtomicBool = AtomicBool::new(false);
    static REFUSE_POLL: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn ready(_: *mut c_void, _: *mut c_void) -> i32 {
        if !WAIT_FOR_RADIO.load(Ordering::Acquire) {
            return 0;
        }
        if REFUSE_POLL.swap(false, Ordering::AcqRel) {
            fixture::CONTROL_SUBMIT_MODE.store(1, Ordering::Release);
        }
        1
    }

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(lifecycle::fixture_stop(), 0);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let configured = |device, isolated| {
        station::prepare(
            &[(LOCAL, "1000", json!({}))],
            &[
                (
                    LOCAL,
                    Kind::Interface,
                    "",
                    json!({"audio":{"device_identifier":device}}),
                ),
                (
                    LOCAL,
                    Kind::PhonePatch,
                    "",
                    json!({"isolate_peers":isolated}),
                ),
            ],
        )
    };
    let mut table = unsafe { fixture::host_descriptor().read() };
    // The native fixture uses its opaque context to enable real RX/TX callbacks.
    table.context = ptr::without_provenance_mut(1);
    table.radio_ready = Some(ready);
    let engine = unsafe {
        lifecycle::fixture_engine(
            configured("usb", true),
            Box::leak(Box::new(table)),
            fixture::control_descriptor(),
        )
    }
    .unwrap();

    WAIT_FOR_RADIO.store(true, Ordering::Release);
    REFUSE_POLL.store(true, Ordering::Release);
    let outcome = lifecycle::reload(&engine, configured("replacement-usb", false));
    WAIT_FOR_RADIO.store(false, Ordering::Release);
    assert_eq!(outcome, Err(RuntimeError::Restore));
    assert!(!REFUSE_POLL.load(Ordering::Acquire));
    assert!(
        engine
            .run(|host| Ok(host.runtime.reload_pending()))
            .unwrap()
    );
    assert!(!engine.modular_observed().status_ready);

    // The regular control pump still owns the pending physical handoff.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let clock = engine.clock();
        let (pending, status) = engine
            .run(move |host| {
                host.pump(clock)?;
                Ok((
                    host.runtime.reload_pending(),
                    host.runtime.status(clock.now_ms),
                ))
            })
            .unwrap();
        if !pending && status.iter().all(|(_, status)| status.retiring.is_none()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "native handoff did not settle: pending={pending}, status={status:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    let confirmation = engine
        .run(|host| {
            let prior = host
                .radio_preparation
                .active_plan(LOCAL)?
                .phone
                .as_ref()
                .unwrap();
            assert!(!prior.settings.isolate_peers && prior.hold_isolation);
            assert!(!prior.confirmed.load(Ordering::Acquire));
            Ok(Arc::clone(&prior.confirmed))
        })
        .unwrap();
    let runtime = NativeRuntime::new(Arc::clone(&engine));
    let mut recovered = runtime
        .prepare(&configured("replacement-usb", false), "reapply-isolation")
        .unwrap();
    let ticket = recovered.radio.clone();
    let expected = Arc::clone(&confirmation);
    engine
        .run(move |host| {
            let next = host.staged_radio(&ticket, LOCAL.parse().unwrap())?;
            let policy = next.phone.as_ref().unwrap();
            assert!(!policy.settings.isolate_peers && policy.hold_isolation);
            assert!(Arc::ptr_eq(&expected, &policy.confirmed));
            Ok(())
        })
        .unwrap();

    runtime
        .prepare_credentials(&mut recovered, &Default::default())
        .unwrap();
    assert_eq!(
        runtime.adopt(recovered).fixture_outcome(),
        AdoptionOutcome::Confirmed
    );
    assert!(confirmation.load(Ordering::Acquire));
    assert!(engine.modular_observed().status_ready);
    assert_eq!(lifecycle::fixture_stop(), 0);
}

#[test]
fn unavailable_link_providers_leave_the_radio_running_and_allow_the_next_edit() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let station = |kind, fields| {
        station::prepare(
            &[(LOCAL, "1000", json!({}))],
            &[
                (
                    LOCAL,
                    Kind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (LOCAL, kind, "", fields),
            ],
        )
    };
    let mut table = service_table();
    table.managed_echo_provider = ptr::null();
    table.asl_provider = ptr::null();
    // SAFETY: the host retains the rest of the complete fixture service table.
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let mut host = Host::fixture_start(
        station(Kind::RxAudio, json!({"output_gain_db":0})),
        media(),
        services,
        Instant::now(),
        clock(),
    )
    .unwrap();
    let incumbent = host.runtime.modular_configuration().unwrap().clone();
    let generation = host.runtime.status(10)[0].1.active.unwrap();
    let port = LOCAL.parse().unwrap();
    for candidate in [
        station(Kind::Echolink, echo_profile()),
        station(
            Kind::Allstarlink,
            json!({"enabled":true,"node_number":1000}),
        ),
    ] {
        let ticket = host.stage_radio_plans(candidate.runtime()).unwrap();
        assert_eq!(
            host.prepare_core(&ticket, Arc::clone(candidate.runtime()), clock()),
            Err(RuntimeError::Preparation)
        );
        assert!(Arc::ptr_eq(
            host.runtime.modular_configuration().unwrap(),
            &incumbent
        ));
        assert_eq!(host.runtime.status(10)[0].1.active, Some(generation));
    }
    host.fixture_reload(
        station(Kind::RxAudio, json!({"output_gain_db":-6})),
        clock(),
    )
    .unwrap();
    assert_eq!(
        host.runtime
            .modular_configuration()
            .unwrap()
            .radio
            .port(port)
            .unwrap()
            .rx_audio
            .output_gain_db,
        -6.0
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn mapped_dtmf_macro_advances_without_civil_scheduling_and_reload_cancels_due_work() {
    use rpt_advanced_core::command_language::MacroOutcome;
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let config = || {
        configuration(
            "usb",
            &[
                (
                    Kind::Command,
                    "",
                    json!({"mappings":{"status":{"command":"*95","protected":false,"action":"call_macro","macro":"report"}}}),
                ),
                (
                    Kind::Macro,
                    "report",
                    json!({"actions":[{"action":"link_status"},{"action":"pause","timing":{"duration_ms":2000}},{"action":"network_status"}]}),
                ),
            ],
        )
    };
    let mut host =
        Host::fixture_start(config(), media(), services(), Instant::now(), clock()).unwrap();
    let now = RuntimeClock {
        civil: None,
        ..clock()
    };
    for digit in "*95".chars() {
        assert!(
            host.runtime
                .digit(LOCAL, DigitEvent::Digit { digit, now_ms: 10 })
                .is_none()
        );
    }
    let Some(DigitOutcome::Mapped(input)) = host.runtime.digit(
        LOCAL,
        DigitEvent::Digit {
            digit: '#',
            now_ms: 10,
        },
    ) else {
        panic!("completed mapping")
    };
    let LinkEffect::CommandQueued(response) =
        host.runtime.dispatch_mapping(LOCAL, input, now).unwrap()
    else {
        panic!("admitted sequence")
    };
    let Some((effect, receipt)) = host.runtime.advance_commands(LOCAL, now).unwrap() else {
        panic!("first status action")
    };
    assert!(matches!(
        &effect,
        LinkEffect::OperatorResponse(reply)
            if matches!(reply.as_ref(), LinkEffect::Telemetry(LinkAction::Status, None))
    ));
    host.immediate(LOCAL, effect, now).unwrap();
    receipt.settle(true);
    assert!(host.runtime.advance_commands(LOCAL, now).unwrap().is_none());
    assert!(
        host.runtime
            .advance_commands(
                LOCAL,
                RuntimeClock {
                    now_ms: 2009,
                    ..now
                }
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(response.outcome(), None);
    host.fixture_reload(
        config(),
        RuntimeClock {
            now_ms: 2010,
            ..now
        },
    )
    .unwrap();
    assert_eq!(response.outcome(), Some(MacroOutcome::Cancelled));
    assert!(
        host.runtime
            .advance_commands(
                LOCAL,
                RuntimeClock {
                    now_ms: 2011,
                    ..now
                }
            )
            .unwrap()
            .is_none()
    );
    assert!(host.fixture_stop(2020));
}

#[test]
fn echo_alias_routing_precedes_allstar_directory_lookup() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = echo_host();
    for (alias, destination) in [
        ("3123456", "EchoLink/123456"),
        ("31002775", "EchoLink/1002775"),
        ("34294967295", "EchoLink/4294967295"),
    ] {
        assert_eq!(host.lookup(LOCAL, alias, None).unwrap(), destination);
        assert_eq!(
            host.lookup(LOCAL, alias, Some("127.0.0.1")),
            Err(RuntimeError::Rejected),
            "a directory address is not Echo QSO admission proof"
        );
    }
    for alias in ["2000", "3000000", "34294967296", "300012x"] {
        assert_eq!(host.lookup(LOCAL, alias, None), Err(RuntimeError::Rejected));
    }
    assert_eq!(
        asl_route(&host, "2000", None).unwrap(),
        "radio@127.0.0.1:4569/2000"
    );
    assert_eq!(
        host.lookup("missing", "3123456", None),
        Err(RuntimeError::MissingNode)
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn incoming_echo_uses_its_validated_qso_and_protocol_qualified_link_key() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = echo_host();
    let (unconfigured, rejected) = crate::link::session::tests::source_peer_on(SECOND_LOCAL);
    assert_eq!(
        host.incoming_peer(unconfigured, "192.0.2.2", clock()),
        Err(RuntimeError::Rejected)
    );
    {
        let rejected = rejected.lock().unwrap();
        assert_eq!(rejected.drops, 1);
        assert!(rejected.bound_radio.is_none());
    }
    for target in [LOCAL, SECOND_LOCAL] {
        let (outgoing, rejected) = crate::link::session::tests::source_peer_on(SECOND_LOCAL);
        assert_eq!(
            host.attach_peer(target, "3002000", Mode::TRANSCEIVE, outgoing, clock()),
            Err(RuntimeError::Rejected)
        );
        let rejected = rejected.lock().unwrap();
        assert_eq!(rejected.drops, 1);
        assert!(rejected.bound_radio.is_none());
    }
    assert!(host.peers.is_empty());

    let (echo, state) = crate::link::session::tests::source_peer_on(LOCAL);
    state.lock().unwrap().continuous_async = true;
    assert_eq!(echo.identity().node(), Some("2000"));
    host.incoming_peer(echo, "192.0.2.2", clock()).unwrap();
    pump_until(&mut host, |host| {
        named_peer_ready(host, "3002000")
            && host
                .runtime
                .status(clock().now_ms)
                .iter()
                .all(|(_, status)| status.retiring.is_none())
    });
    assert!(host.peers.iter().any(|peer| peer.remote == "3002000"));
    let bound = state.lock().unwrap().bound_radio.clone();
    assert_eq!(bound.as_deref(), Some(LOCAL));
    let (duplicate, rejected) = crate::link::session::tests::source_peer_on(LOCAL);
    assert!(host.incoming_peer(duplicate, "192.0.2.2", clock()).is_err());
    assert_eq!(rejected.lock().unwrap().drops, 1);
    assert!(rejected.lock().unwrap().bound_radio.is_none());
    // A numeric collision is a different protocol, but IAX still needs its own
    // source authentication before the controller's common admission policy.
    let (iax, rejected) = peer(8000);
    assert!(host.incoming_peer(iax, "192.0.2.2", clock()).is_err());
    assert_eq!(rejected.lock().unwrap().drops, 1);
    let (iax, _) = peer(8000);
    assert!(asl_route(&host, "2000", Some("192.0.2.2")).is_err());
    assert!(asl_route(&host, "2000", Some("127.0.0.1")).is_ok());
    host.runtime
        .authorize_incoming(LOCAL, "2000", true)
        .unwrap();
    host.accept_verified_peer(LOCAL, "2000", iax, clock())
        .unwrap();
    assert_eq!(host.peers.len(), 2);
    assert!(host.peers.iter().any(|peer| peer.remote == "2000"));
    let origin = host
        .peers
        .iter()
        .find(|peer| peer.remote == "2000")
        .unwrap()
        .control
        .text_origin();
    host.human_text(
        LOCAL,
        rpt_advanced_core::link::HumanMessage {
            origin,
            source: "2000".into(),
            represented_source: None,
            audience: rpt_advanced_core::link::TextAudience::Broadcast,
            body: Arc::from("literal crossover text"),
        },
    );
    pump_until(&mut host, |host| {
        state.lock().unwrap().texts == [b"2000>literal crossover text".to_vec()]
            && host.peers.iter().all(|peer| peer.control.status_connected)
    });

    let port = LOCAL.parse().unwrap();
    let owners = [(port, host.handoff_owner(LOCAL).unwrap())].into();
    let connection = |host: &Host, remote| {
        host.peers
            .iter()
            .find(|peer| peer.remote == remote)
            .unwrap()
            .control
            .connection_generation()
    };
    let echo_connection = connection(&host, "3002000");
    let asl_connection = connection(&host, "2000");
    assert_ne!(echo_connection, asl_connection);

    // A connected transport can be observed before its ingress is published.
    // Retain the first complete live sample for the identity and meter checks.
    let mut live = None;
    pump_until(&mut host, |host| {
        let sample = host.live_domain(&owners, clock()).unwrap();
        if sample.ports[&port].peers.len() < 2 {
            return false;
        }
        live = Some(sample);
        true
    });
    let live = live.unwrap();
    let peers = &live.ports[&port];
    assert_eq!(peers.peers.len(), 2);
    assert_eq!(peers.link_meters.len(), 2);
    for (kind, generation) in [
        ("allstarlink", asl_connection),
        ("echolink", echo_connection),
    ] {
        let peer = peers.peers.iter().find(|peer| peer.kind == kind).unwrap();
        assert_eq!(peer.node.as_deref(), Some("2000"));
        assert_eq!(peer.connection, Some(generation));
        assert!(
            peers
                .link_meters
                .contains_key(&(format!("{kind}:2000"), generation))
        );
    }

    host.detach(LOCAL, "3002000", clock().now_ms);
    let retired = host.live_domain(&owners, clock()).unwrap();
    let peers = &retired.ports[&port];
    assert_eq!(peers.peers.len(), 1);
    assert_eq!(peers.peers[0].connection, Some(asl_connection));
    assert_eq!(peers.link_meters.len(), 1);
    assert!(
        peers
            .link_meters
            .contains_key(&("allstarlink:2000".to_owned(), asl_connection))
    );
    assert!(host.fixture_stop(20));
    assert_eq!(state.lock().unwrap().drops, 1);
    assert_eq!(
        state.lock().unwrap().texts,
        [b"2000>literal crossover text".to_vec()]
    );
}

#[test]
fn echo_disconnect_announces_and_releases_the_verified_peer() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = echo_host();
    let (echo, state) = crate::link::session::tests::source_peer_on(LOCAL);
    state.lock().unwrap().continuous_async = true;
    host.incoming_peer(echo, "192.0.2.2", clock()).unwrap();
    pump_until(&mut host, |host| {
        named_peer_ready(host, "3002000")
            && host
                .runtime
                .status(clock().now_ms)
                .iter()
                .all(|(_, status)| status.retiring.is_none())
    });
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    assert!(render_queued_telemetry(&mut host, &mut owners));
    let effect = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::Disconnect, "30002000"),
            clock(),
            false,
        )
        .unwrap();
    host.immediate(LOCAL, effect, clock()).unwrap();
    let port = LOCAL.parse().unwrap();
    let active = [(port, host.handoff_owner(LOCAL).unwrap())].into();
    let domain = host.live_domain(&active, clock()).unwrap();
    let receipt = domain.ports[&port].last_disconnect.as_ref().unwrap();
    assert_eq!(receipt.peer_nodes, ["3002000"]);
    assert_eq!(receipt.removed_count, 1);
    assert!(render_queued_telemetry(&mut host, &mut owners));
    pump_until(&mut host, |_| state.lock().unwrap().drops == 1);
    assert!(host.peers.is_empty());
    assert!(host.status_text(LOCAL).unwrap().contains("no active links"));
    lease.lock().unwrap().owners = Some(owners);
    assert!(host.fixture_stop(20));
}

#[test]
fn echo_account_status_is_visible_without_active_links() {
    unsafe extern "C" fn failed_status(
        _: *mut c_void,
        _: *const std::ffi::c_char,
        _: usize,
        _: abi::rptadv_text_sink_v1,
        _: *mut c_void,
    ) -> i32 {
        -1
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = host();
    let text = host.status_text(LOCAL).unwrap();
    assert!(text.contains("no active links"), "{text}");
    assert!(text.contains("echo-account fixture-state=online"), "{text}");
    let mut table = service_table();
    table.echo_account_status = Some(failed_status);
    host.services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let text = host.status_text(LOCAL).unwrap();
    assert!(text.contains("no active links"), "{text}");
    assert!(text.contains("echo-account status-unavailable"), "{text}");
    table.echo_account_status = None;
    host.services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let text = host.status_text(LOCAL).unwrap();
    assert!(text.contains("no active links"), "{text}");
    assert!(!text.contains("echo-account"), "{text}");
    assert!(host.fixture_stop(20));
}

#[test]
fn echo_status_reports_provider_metadata_from_the_peer_owner() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = echo_host();
    let (echo, state) = crate::link::session::tests::source_peer_on(LOCAL);
    let mut observation = abi::rptadv_peer_observation_v1 {
        struct_size: std::mem::size_of::<abi::rptadv_peer_observation_v1>() as u32,
        abi_version: abi::RPTADV_PEER_OBSERVATION_ABI_VERSION,
        echo_valid: 1,
        echo_state: 1,
        echo_codec: 1,
        echo_transport: 1,
        echo_raw_receiving: 1,
        echo_selected: 1,
        echo_last_valid_age_ms: 42,
        echo_heartbeat_due_ms: u64::MAX,
        echo_liveness_due_ms: u64::MAX,
        echo_ingress_bytes: 128,
        ingress_capacity_packets: 64,
        // SAFETY: the observation is a scalar-only ABI record with optional zero counters.
        ..unsafe { std::mem::zeroed() }
    };
    observation.echo_cause_detail[..6].copy_from_slice(b"Active");
    {
        let mut state = state.lock().unwrap();
        state.continuous_async = true;
        state.echo_observation = Some(observation);
    }
    host.incoming_peer(echo, "192.0.2.2", clock()).unwrap();
    pump_until(&mut host, |host| {
        host.status_text(LOCAL)
            .unwrap()
            .contains("echo state=connected")
    });
    let status = host.status_text(LOCAL).unwrap();
    assert!(status.contains("cause=none detail=\"Active\""), "{status}");
    assert!(
        status.contains("codec=speex transport=proxy raw-receiving=1 selected=1"),
        "{status}"
    );
    assert!(status.contains("last-valid-age=42ms"), "{status}");
    assert!(status.contains("heartbeat-in=inactive"), "{status}");
    assert!(status.contains("ingress-retained-bytes=128"), "{status}");
    assert!(state.lock().unwrap().observe_calls > 0);
    assert!(host.fixture_stop(20));
    assert_eq!(state.lock().unwrap().drops, 1);
}

#[test]
fn echo_policy_reload_retains_qso_and_credential_rotation_retires_it() {
    use crate::management::native::AccountCredentials;
    use rpt_advanced_core::config::{
        EchoLinkAnnouncement, resources::profiles::credentials::CredentialSlot,
    };

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = echo_host();
    let binding = host.echo.observations().next().unwrap();
    let (station, account, label) = binding;
    let slot = CredentialSlot::Directory;
    let version = host
        .radio_preparation
        .credentials
        .as_deref()
        .unwrap()
        .version(account, slot)
        .unwrap();

    let (echo, state) = crate::link::session::tests::source_peer_on(LOCAL);
    state.lock().unwrap().continuous_async = true;
    host.incoming_peer(echo, "192.0.2.2", clock()).unwrap();
    let peer_ready = |host: &mut Host| {
        named_peer_ready(host, "3002000")
            && host
                .runtime
                .status(clock().now_ms)
                .iter()
                .all(|(_, status)| status.retiring.is_none())
    };
    pump_until(&mut host, peer_ready);
    let connection = host.peers[0].control.connection_generation();
    let mut profile = echo_profile();
    profile["announcement"] = json!("off");
    let candidate = || {
        configuration(
            "usb",
            &[
                (Kind::Echolink, "", profile.clone()),
                (
                    Kind::TelemetrySettings,
                    "",
                    json!({"morse":{"timing":{"speed_wpm":100}}}),
                ),
            ],
        )
    };
    let credentials = AccountCredentials::fixture(&[(account, slot, version, b"fixture")]);
    host.fixture_reload_with_credentials(candidate(), clock(), None, credentials)
        .unwrap();
    let updated = host.runtime.modular_configuration().unwrap();
    let (_, port) = updated
        .protocols
        .ports()
        .find(|(id, _)| *id == station)
        .unwrap();
    assert_eq!(
        port.echolink.as_ref().unwrap().settings.announcement,
        EchoLinkAnnouncement::Off
    );
    assert_eq!(host.echo.observations().next(), Some(binding));
    pump_until(&mut host, peer_ready);
    assert_eq!(host.peers[0].control.connection_generation(), connection);
    assert_eq!(state.lock().unwrap().drops, 0);

    let rotated = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee".parse().unwrap();
    let credentials = AccountCredentials::fixture(&[(account, slot, rotated, b"rotated")]);
    host.fixture_reload_with_credentials(candidate(), clock(), None, credentials)
        .unwrap();
    pump_until(&mut host, |host| {
        host.peers.is_empty() && state.lock().unwrap().drops == 1
    });
    let (next_station, next_account, next_label) = host.echo.observations().next().unwrap();
    assert_eq!((next_station, next_account), (station, account));
    assert_ne!(next_label, label);
    assert!(host.echo.accepts(LOCAL));
    assert!(host.fixture_stop(20));
}

#[test]
fn direct_echo_binding_changes_retire_only_echo_and_fence_lookup_until_publication() {
    use crate::management::native::AccountCredentials;
    use rpt_advanced_core::config::resources::profiles::credentials::CredentialSlot;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let candidate = |profile| configuration("usb", &[(Kind::Echolink, "", profile)]);
    for (field, value) in [
        ("callsign", json!("N0TEST-R")),
        ("node_number", json!(123457)),
        ("bind_address", json!("127.0.0.1")),
    ] {
        let mut host = echo_station(candidate(echo_profile()), LOCAL, media());
        let (station, account, label) = host.echo.observations().next().unwrap();
        let slot = CredentialSlot::Directory;
        let version = host
            .radio_preparation
            .credentials
            .as_deref()
            .unwrap()
            .version(account, slot)
            .unwrap();
        let credentials = AccountCredentials::fixture(&[(account, slot, version, b"fixture")]);

        let ordinary = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
        let ordinary_generation = host.peers[0].control.connection_generation();
        let (echo, qso) = crate::link::session::tests::source_peer_on(LOCAL);
        qso.lock().unwrap().continuous_async = true;
        host.incoming_peer(echo, "192.0.2.2", clock()).unwrap();
        pump_until(&mut host, |host| {
            named_peer_ready(host, "2000")
                && named_peer_ready(host, "3002000")
                && host
                    .runtime
                    .status(clock().now_ms)
                    .iter()
                    .all(|(_, status)| status.active.is_some() && status.retiring.is_none())
        });
        assert_eq!(
            host.lookup(LOCAL, "3002001", None).unwrap(),
            "EchoLink/2001"
        );

        let mut next = echo_profile();
        next[field] = value;
        let mut adoption = host
            .fixture_begin_reload_with_credentials(candidate(next), clock(), None, credentials)
            .unwrap_or_else(|error| panic!("{field}: begin replacement: {error:?}"));
        assert_eq!(
            host.lookup(LOCAL, "3002001", None),
            Err(RuntimeError::Rejected),
            "{field}: an outgoing QSO must wait for the replacement binding"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !adoption.poll(&mut host, clock()).unwrap() {
            assert!(
                Instant::now() < deadline,
                "{field}: account adoption stalled"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        pump_until(&mut host, |host| {
            named_peer_ready(host, "2000")
                && host.peers.len() == 1
                && qso.lock().unwrap().drops == 1
        });
        assert_eq!(
            host.peers[0].control.connection_generation(),
            ordinary_generation,
            "{field}"
        );
        assert_eq!(ordinary.lock().unwrap().drops, 0, "{field}");
        let (next_station, next_account, next_label) = host.echo.observations().next().unwrap();
        assert_eq!((next_station, next_account), (station, account));
        assert_ne!(next_label, label, "{field}");
        assert_eq!(
            host.lookup(LOCAL, "3002001", None).unwrap(),
            "EchoLink/2001"
        );
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn direct_echo_account_waits_for_an_admitted_wake_before_replacing_its_binding() {
    use crate::management::native::AccountCredentials;
    use rpt_advanced_core::config::resources::profiles::credentials::CredentialSlot;
    use std::{num::NonZeroU64, sync::mpsc::sync_channel};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = echo_host();
    let initial = host.echo.observations().next().unwrap();
    let (echo, peer) = crate::link::session::tests::source_peer_with_paused_wake(LOCAL);
    peer.lock().unwrap().continuous_async = true;
    host.incoming_peer(echo, "192.0.2.2", clock()).unwrap();
    pump_until(&mut host, |host| named_peer_ready(host, "3002000"));

    let incumbent = host.radio_preparation.credentials.clone().unwrap();
    let slot = CredentialSlot::Directory;
    let version = incumbent.version(initial.1, slot).unwrap();
    let credentials = AccountCredentials::fixture(&[(initial.1, slot, version, b"fixture")]);
    let mut next = echo_profile();
    next["callsign"] = json!("N0TEST-R");
    let candidate = configuration("usb", &[(Kind::Echolink, "", next)]);
    let attempt = NonZeroU64::new(2).unwrap();
    let services = host.services;
    host.asl
        .prepare(services, attempt, candidate.runtime(), &credentials)
        .unwrap();
    host.echo
        .prepare(
            services,
            attempt,
            candidate.runtime(),
            &credentials,
            Some(&incumbent),
        )
        .unwrap();

    let (entered, waiting) = sync_channel(1);
    let (release, paused) = sync_channel(1);
    peer.lock().unwrap().next_wake_pause = Some((entered, paused));
    let wake = host.peers[0].control.wake();
    let notifier = std::thread::spawn(move || wake.notify());
    waiting.recv_timeout(Duration::from_secs(3)).unwrap();
    let progress = host.step_network_accounts(attempt, 1);
    let detached_early = peer.lock().unwrap().async_detaches;
    release.send(()).unwrap();
    notifier.join().unwrap();

    assert_eq!(progress, Ok(false));
    assert_eq!(detached_early, 0);
    for phase in [1, 3, 4] {
        assert_eq!(host.step_network_accounts(attempt, phase), Ok(true));
    }
    host.finish_asl_selection(attempt).unwrap();
    assert_eq!(peer.lock().unwrap().async_detaches, 1);
    assert_eq!(peer.lock().unwrap().drops, 1);
    assert_eq!(host.echo.observations().next(), Some(initial));
    assert!(host.fixture_stop(20));
}

#[test]
fn echo_ring_policy_survives_prepared_generation() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = echo_host();
    let (io, _) = crate::link::session::tests::source_peer_on(LOCAL);
    let (_, outbound) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
    let (session, control) = PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    host.peers.push(PeerOwner {
        superseded: false,
        local: LOCAL.into(),
        remote: "2000".into(),
        mode: Mode::TRANSCEIVE,
        group: None,
        announced: false,
        control,
    });
    let candidate = prepared(
        LOCAL,
        host.runtime.settings(LOCAL).unwrap(),
        StationPeers {
            links: &host.peers,
            calls: Some(&host.phone_calls),
            applications: &[],
        },
        media_worker(&mut host.media_workers, LOCAL).unwrap(),
        &mut host.text,
        host.services,
        StationAudio::Modular(host.radio_preparation.active_plan(LOCAL).unwrap()),
    )
    .unwrap();
    assert_eq!(candidate.control.redirects.len(), 1);
    let PeerCommand::Redirect {
        inbound,
        dtmf_muting: true,
        ..
    } = &candidate.control.redirects[0].1
    else {
        panic!("missing replacement ring");
    };
    assert!(matches!(inbound.observer().policy(), InboundPolicy::Echo));
    session.stop();
    drop(candidate);
    assert!(host.fixture_stop(20));
}

#[test]
fn text_forwarding_host_uses_current_connection_and_never_reflects_to_ingress() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = host();
    let ingress = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let egress = attach(&mut host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let (io, audio_only) = crate::link::session::tests::peer_without_text(48000);
    host.runtime.incoming(LOCAL, "6000", true).unwrap();
    host.attach_peer(LOCAL, "6000", Mode::TRANSCEIVE, io, clock())
        .unwrap();
    ingress
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"M 4000 0 literal human text"));
    pump_until(&mut host, |_| {
        egress
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text == b"M 4000 0 literal human text")
    });
    assert!(
        !ingress
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text.starts_with(b"M "))
    );
    assert_eq!(
        egress
            .lock()
            .unwrap()
            .texts
            .iter()
            .filter(|text| text.starts_with(b"M "))
            .count(),
        1
    );
    assert!(
        !audio_only
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text.starts_with(b"M ")),
        "audio-only peers must not inherit globally available text callbacks"
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn text_lifecycle_directed_message_never_plays_at_another_local_station() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let config = stations(
        &[
            (LOCAL, "1000", "usb", json!({})),
            (SECOND_LOCAL, "1001", "usb2", json!({})),
        ],
        &[
            (SECOND_LOCAL, Kind::Echolink, "", echo_profile()),
            (
                station::SITE,
                Kind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
            ),
        ],
    );
    let mut host = echo_station(
        config,
        SECOND_LOCAL,
        crate::media::text::tests::preparer(Arc::default()),
    );
    let ingress = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let egress = attach(&mut host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE);
    host.runtime.incoming(SECOND_LOCAL, "5000", true).unwrap();
    let (io, other_station) = peer(48000);
    host.attach_peer(SECOND_LOCAL, "5000", Mode::TRANSCEIVE, io, clock())
        .unwrap();
    pump_until(&mut host, |host| {
        host.runtime
            .node(SECOND_LOCAL)
            .unwrap()
            .links()
            .ingress_receive_status()
            .any(|(identity, _)| identity.node() == Some("5000"))
    });
    // A different station may be earlier in both ingress and forwarding scans.
    host.peers.rotate_right(1);
    let owners = [LOCAL, SECOND_LOCAL]
        .into_iter()
        .map(|port| (port.parse().unwrap(), host.handoff_owner(port).unwrap()))
        .collect::<std::collections::BTreeMap<_, _>>();
    let snapshot = host.live_domain(&owners, clock()).unwrap();
    for (port, expected) in [
        (LOCAL, &["2000", "3000"][..]),
        (SECOND_LOCAL, &["5000"][..]),
    ] {
        let status = &snapshot.ports[&port.parse().unwrap()];
        let mut observed: Vec<_> = status
            .peers
            .iter()
            .filter_map(|peer| peer.node.as_deref())
            .collect();
        observed.sort_unstable();
        assert_eq!(observed.as_slice(), expected);
    }
    let mut obsolete_owners = owners;
    *obsolete_owners
        .get_mut(&SECOND_LOCAL.parse().unwrap())
        .unwrap() += 1;
    assert!(matches!(
        host.live_domain(&obsolete_owners, clock()),
        Err(RuntimeError::Rejected)
    ));
    let origin = host
        .peers
        .iter()
        .find(|peer| peer.remote == "2000")
        .unwrap()
        .control
        .text_origin();
    host.human_text(
        LOCAL,
        rpt_advanced_core::link::HumanMessage {
            origin: origin.clone(),
            source: "4000".into(),
            represented_source: None,
            audience: rpt_advanced_core::link::TextAudience::Node("1001".into()),
            body: Arc::from("B for the other station"),
        },
    );
    assert_eq!(host.text.observation().admitted, 0);
    for peer in [&ingress, &egress, &other_station] {
        assert!(
            !peer
                .lock()
                .unwrap()
                .texts
                .iter()
                .any(|text| text.starts_with(b"M "))
        );
    }
    for (destination, expected_admitted) in
        [("3123456", 0), ("N0CALL-R", 0), ("9000", 0), ("1000", 1)]
    {
        host.human_text(
            LOCAL,
            rpt_advanced_core::link::HumanMessage {
                origin: origin.clone(),
                source: "4000".into(),
                represented_source: None,
                audience: rpt_advanced_core::link::TextAudience::Node(destination.into()),
                body: Arc::from("B directed speech"),
            },
        );
        assert_eq!(host.text.observation().admitted, expected_admitted);
    }
    host.human_text(
        LOCAL,
        rpt_advanced_core::link::HumanMessage {
            origin: origin.clone(),
            source: "4000".into(),
            represented_source: None,
            audience: rpt_advanced_core::link::TextAudience::Broadcast,
            body: Arc::from("B for this station and its peers"),
        },
    );
    assert_eq!(host.text.observation().admitted, 2);
    host.peers
        .iter()
        .find(|peer| peer.remote == "2000")
        .unwrap()
        .control
        .stop();
    host.human_text(
        LOCAL,
        rpt_advanced_core::link::HumanMessage {
            origin,
            source: "4000".into(),
            represented_source: None,
            audience: rpt_advanced_core::link::TextAudience::Broadcast,
            body: Arc::from("B from an ended connection"),
        },
    );
    assert_eq!(host.text.observation().admitted, 2);
    assert!(host.fixture_stop(20));
}

#[test]
fn replacing_a_peer_quiesces_only_the_retired_connection() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mapped_host(
        json!({"check":{"command":"6","protected":false,"action":"rx_mute_toggle","target":"port"}}),
    );
    attach(&mut host, "4000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let old = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    pump_until(&mut host, |host| {
        host.peers
            .iter()
            .any(|peer| peer.remote == "2000" && peer.announced)
    });
    // The current provider reads the complete mute command. Leave its receipts
    // queued on the host until the reconnect below has installed a new owner.
    old.lock()
        .unwrap()
        .input
        .extend([Input::Digit(b'6'), Input::Digit(b'#')]);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !old.lock().unwrap().input.is_empty() {
        assert!(
            Instant::now() < deadline,
            "old provider did not read the command"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let retired = host
        .peers
        .iter()
        .find(|peer| peer.remote == "2000")
        .unwrap()
        .control
        .connection_generation();
    let dtmf_muting = host.runtime.settings(LOCAL).unwrap().dtmf_muting;
    let old_control = &mut host
        .peers
        .iter_mut()
        .find(|peer| peer.control.connection_generation() == retired)
        .unwrap()
        .control;
    let PeerAudio {
        inbound, outbound, ..
    } = PeerAudio::prepare(
        old_control.snapshot().unwrap().input_rate,
        old_control.inbound_policy(),
        &old_control.reply_target(),
        None,
        false,
        48_000 / 5,
    )
    .unwrap();
    let delayed = inbound.observer().signals().reply_target();
    let ingress_graph_generation = old_control.text_origin().station_generation;
    old_control
        .send(PeerCommand::Redirect {
            inbound,
            outbound,
            ingress_graph_generation,
            dtmf_muting,
        })
        .ok()
        .unwrap();
    // A following wire-text receipt proves the serial owner already queued the redirect
    // acknowledgment. Leave that event with Host until the reconnect marks it superseded.
    let marker = c"D 2000 1000 511 6";
    old_control
        .send(PeerCommand::Text {
            text: marker.into(),
            advisory: false,
        })
        .ok()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !old
        .lock()
        .unwrap()
        .texts
        .iter()
        .any(|s| s == marker.to_bytes())
    {
        assert!(
            Instant::now() < deadline,
            "old peer did not process its redirect"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!delayed.ended());
    // Logical removal and physical detach run as separate executor operations.
    // An incoming replacement may be admitted between those operations.
    let effect = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::Disconnect, "2000"),
            clock(),
            false,
        )
        .unwrap();
    assert!(matches!(effect, LinkEffect::Detach(_)));
    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    let (io, replacement) = peer(48000);
    host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock())
        .unwrap();
    let current = host
        .peers
        .iter()
        .find(|peer| peer.remote == "2000" && !peer.superseded)
        .unwrap()
        .control
        .connection_generation();
    assert_ne!(retired, current);
    #[cfg(target_os = "linux")]
    let live_connections = |host: &mut Host| {
        let port = LOCAL.parse().unwrap();
        let owners = std::collections::BTreeMap::from([(port, host.handoff_owner(LOCAL).unwrap())]);
        host.live_domain(&owners, clock()).unwrap().ports[&port]
            .peers
            .iter()
            .filter_map(|peer| peer.connection)
            .collect::<Vec<_>>()
    };
    #[cfg(target_os = "linux")]
    assert!(!live_connections(&mut host).contains(&retired));
    let origin = host
        .peers
        .iter()
        .find(|peer| peer.remote == "4000")
        .unwrap()
        .control
        .text_origin();
    host.human_text(
        LOCAL,
        rpt_advanced_core::link::HumanMessage {
            origin,
            source: "4000".into(),
            represented_source: None,
            audience: rpt_advanced_core::link::TextAudience::Broadcast,
            body: Arc::from("one copy per connection"),
        },
    );
    pump_until(&mut host, |host| {
        // Chat can reach the worker before the host acknowledges the ingress redirect.
        host.peers
            .iter()
            .any(|peer| peer.control.connection_generation() == current && peer.announced)
            && old.lock().unwrap().drops == 1
            && replacement
                .lock()
                .unwrap()
                .texts
                .iter()
                .any(|text| text == b"M 4000 0 one copy per connection")
    });
    let count = |state: &Mutex<crate::link::session::tests::State>| {
        state
            .lock()
            .unwrap()
            .texts
            .iter()
            .filter(|text| text.starts_with(b"M "))
            .count()
    };
    assert_eq!(count(&old), 0);
    assert_eq!(count(&replacement), 1);
    #[cfg(target_os = "linux")]
    {
        let unaffected = host
            .peers
            .iter()
            .find(|peer| peer.remote == "4000")
            .unwrap()
            .control
            .connection_generation();
        let published = live_connections(&mut host);
        assert!(published.contains(&current));
        assert!(published.contains(&unaffected));
        assert!(!published.contains(&retired));
    }
    let surviving = host
        .peers
        .iter()
        .find(|peer| peer.control.connection_generation() == current)
        .unwrap()
        .control
        .reply_target();
    host.detach_connection(LOCAL, "2000", Some(retired), clock().now_ms);
    assert!(delayed.ended());
    assert!(!surviving.ended());
    assert!(
        !host
            .runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted,
        "a command queued by the retired connection must not change the port"
    );
    let links = host.runtime.node(LOCAL).unwrap().links();
    assert!(
        links
            .peer_digit("2000", '6', clock().now_ms, surviving.clone())
            .is_none()
    );
    let Some(DigitOutcome::Mapped(input)) =
        links.peer_digit("2000", '#', clock().now_ms, surviving)
    else {
        panic!("live source mapping")
    };
    assert!(host.runtime.dispatch_mapping(LOCAL, input, clock()).is_ok());
    assert!(
        host.runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted
    );
    replacement
        .lock()
        .unwrap()
        .input
        .extend([Input::Digit(b'6'), Input::Digit(b'#')]);
    pump_until(&mut host, |host| {
        !host
            .runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted
    });
    assert!(host.fixture_stop(20));
}

#[test]
fn registered_control_digit_and_logical_disconnect_choose_current_transport() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = host();
    let old = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    host.runtime
        .command(
            LOCAL,
            operation(LinkAction::Disconnect, "2000"),
            clock(),
            false,
        )
        .unwrap();
    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    let (io, current) = peer(48000);
    host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock())
        .unwrap();
    let logical = host
        .peers
        .iter()
        .find(|p| !p.superseded && p.remote == "2000")
        .unwrap()
        .control
        .reply_target();
    host.immediate(
        LOCAL,
        LinkEffect::ForwardDigits(vec![("2000".into(), "D 2000 1000 1 5".into())]),
        clock(),
    )
    .unwrap();
    pump_until(&mut host, |_| {
        current
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|t| t == b"D 2000 1000 1 5")
    });
    assert!(
        !old.lock()
            .unwrap()
            .texts
            .iter()
            .any(|t| t == b"D 2000 1000 1 5")
    );
    host.detach(LOCAL, "2000", clock().now_ms);
    assert!(logical.ended());
    assert!(
        host.peers
            .iter()
            .all(|p| p.remote != "2000" || p.superseded)
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn text_forwarding_backpressure_does_not_block_local_speech() {
    struct Resume(Arc<Barrier>);
    impl Drop for Resume {
        fn drop(&mut self) {
            self.0.wait();
        }
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let egress = attach(&mut host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let origin = host.peers[0].control.text_origin();
    // Park the owner before filling: the text callback locks after the queue pop.
    let pause = Arc::new(Barrier::new(2));
    egress.lock().unwrap().pause = Some(pause.clone());
    pause.wait();
    let resume = Resume(pause);
    let control = &mut host.peers[1].control;
    while control
        .send(PeerCommand::Text {
            text: CString::new("queue pressure").unwrap(),
            advisory: false,
        })
        .is_ok()
    {}
    host.human_text(
        LOCAL,
        rpt_advanced_core::link::HumanMessage {
            origin,
            source: "2000".into(),
            represented_source: None,
            audience: rpt_advanced_core::link::TextAudience::Broadcast,
            body: Arc::from("B still local"),
        },
    );
    assert_eq!(host.text.observation().forwarding_rejected, 1);
    assert_eq!(host.text.observation().admitted, 1);
    drop(resume);
    assert!(host.fixture_stop(20));
}

pub(super) fn receive_rf_digits(owners: &mut AudioOwners, digits: &str, received_ms: u64) {
    for digit in digits.chars() {
        let (row, column) = match digit {
            '*' => (941.0, 1209.0),
            'A' => (697.0, 1633.0),
            'B' => (770.0, 1633.0),
            '#' => (941.0, 1477.0),
            _ => panic!("unexpected fixture digit {digit}"),
        };
        for block in 0..5 {
            let mut pcm = (0..612)
                .map(|offset| {
                    let time = (block * 612 + offset) as f32 / 48000.0;
                    if block < 2 {
                        0.031
                            * ((std::f32::consts::TAU * row * time).sin()
                                + (std::f32::consts::TAU * column * time).sin())
                    } else {
                        0.0
                    }
                })
                .collect::<Vec<_>>();
            owners
                .0
                .acquire()
                .unwrap()
                .state()
                .process(true, &mut pcm, received_ms);
        }
    }
}

#[test]
fn local_radio_digits_reach_the_same_control_dispatch_as_peer_digits() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mapped_host(
        json!({"test":{"command":"*AB","protected":false,"action":"rx_mute_toggle","target":"port"}}),
    );
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    receive_rf_digits(&mut owners, "*AB#", 1000);
    host.pump(clock()).unwrap();
    assert!(
        host.runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted,
        "decoded RF symbols must invoke the managed port mapping"
    );
    lease.lock().unwrap().owners = Some(owners);
    assert!(host.fixture_stop(20));
}

#[test]
fn rf_keypad_test_reports_captured_digits_only_after_unkey() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mapped_host(json!({
        "keypad_test": {"command":"*AB","protected":false,"action":"start_pad_test"}
    }));
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    let at = |now_ms| RuntimeClock { now_ms, ..clock() };

    receive_rf_digits(&mut owners, "*AB#", 1000);
    host.pump(at(1000)).unwrap();
    receive_rf_digits(&mut owners, "BA#", 1050);
    host.pump(at(1050)).unwrap();
    assert!(host.take_operations().is_empty());

    owners
        .0
        .acquire()
        .unwrap()
        .state()
        .process(false, &mut [0.0; 96], 1100);
    host.pump(at(1100)).unwrap();
    let operations = host.take_operations();
    let [(local, DigitOutcome::PadTest(report))] = operations.as_slice() else {
        panic!("expected a single keypad report after RF unkey: {operations:?}");
    };
    assert_eq!(local, LOCAL);
    assert_eq!(report.digits, "BA#");
    assert!(!report.overflowed);

    lease.lock().unwrap().owners = Some(owners);
    assert!(host.fixture_stop(1200));
}

#[test]
fn rf_command_deadline_preserves_the_next_prefix_and_input_loss_discards_a_partial_command() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = Host::fixture_start(
        configuration("usb", &[(Kind::Command, "", json!({
            "inactivity_timeout_ms": 1500,
            "mappings": {"mute": {"command":"*AB", "protected":false, "action":"rx_mute_toggle", "target":"port"}}
        }))]),
        media(),
        services(),
        Instant::now(),
        clock(),
    ).unwrap();
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    let at = |now_ms| RuntimeClock { now_ms, ..clock() };
    let muted = |host: &mut Host| {
        host.runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted
    };

    receive_rf_digits(&mut owners, "*AB", 1000);
    host.pump(at(1000)).unwrap();
    assert!(
        !muted(&mut host),
        "the complete mapping waits for a boundary"
    );

    // The configured deadline precedes the detector's 3000 ms idle tick.
    receive_rf_digits(&mut owners, "*", 2500);
    host.pump(at(2500)).unwrap();
    assert!(
        muted(&mut host),
        "the old mapping completed at its deadline"
    );
    receive_rf_digits(&mut owners, "AB#", 2600);
    host.pump(at(2600)).unwrap();
    assert!(!muted(&mut host), "the new prefix was retained");

    receive_rf_digits(&mut owners, "*A", 2800);
    host.pump(at(2800)).unwrap();
    // One more physical unkey than fits in the bounded receiver event queue.
    for edge in 0..257 {
        let mut callback = owners.0.acquire().unwrap();
        let mut silence = [0.0; 96];
        callback
            .state()
            .process(true, &mut silence, 2810 + 4 * edge);
        callback
            .state()
            .process(false, &mut silence, 2812 + 4 * edge);
    }
    host.pump(at(3900)).unwrap();
    receive_rf_digits(&mut owners, "B#", 3910);
    host.pump(at(3910)).unwrap();
    assert!(
        !muted(&mut host),
        "a suffix cannot complete the lost prefix"
    );
    receive_rf_digits(&mut owners, "*AB#", 4000);
    host.pump(at(4000)).unwrap();
    assert!(muted(&mut host), "a fresh complete mapping is accepted");
    lease.lock().unwrap().owners = Some(owners);
    assert!(host.fixture_stop(4001));
}

#[test]
fn an_echolink_only_port_uses_its_callsign_for_locally_addressed_text() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let config = station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (
                LOCAL,
                Kind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (LOCAL, Kind::Echolink, "", echo_profile()),
            (
                LOCAL,
                Kind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
            ),
        ],
    );
    let speech = Arc::<crate::media::text::tests::SpeechFixture>::default();
    let mut host = echo_station(
        config,
        LOCAL,
        crate::media::text::tests::preparer(Arc::clone(&speech)),
    );
    confirmed_voice_tests::attach_text_fixture(&mut host);
    let (echo, state) = crate::link::session::tests::source_peer_on(LOCAL);
    state.lock().unwrap().continuous_async = true;
    host.incoming_peer(echo, "127.0.0.1", clock()).unwrap();
    pump_until(&mut host, |host| named_peer_ready(host, "3002000"));
    let origin = host.peers[0].control.text_origin();

    for (destination, body) in [
        ("1000", "not addressed to EchoLink"),
        ("N0CALL-R", "locally addressed EchoLink message"),
    ] {
        host.human_text(
            LOCAL,
            HumanMessage {
                origin: origin.clone(),
                source: "3002000".into(),
                represented_source: None,
                audience: TextAudience::Node(destination.into()),
                body: Arc::from(body),
            },
        );
    }
    pump_until(&mut host, |_| !speech.opened.lock().unwrap().is_empty());
    assert_eq!(host.text.observation().admitted, 1);
    assert!(speech.opened.lock().unwrap()[0].contains("locally addressed EchoLink message"));
    assert!(host.fixture_stop(20));
}

#[test]
fn text_lifecycle_host_admits_local_speech_and_fences_same_device_reload() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let config = || {
        configuration(
            "usb",
            &[(
                Kind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
            )],
        )
    };
    let speech = Arc::<crate::media::text::tests::SpeechFixture>::default();
    let mut host = Host::fixture_start(
        config(),
        crate::media::text::tests::preparer(speech.clone()),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    confirmed_voice_tests::attach_text_fixture(&mut host);
    let ingress = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let egress = attach(&mut host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let old = host
        .peers
        .iter()
        .find(|peer| peer.remote == "2000")
        .unwrap()
        .control
        .text_origin();
    ingress
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"M 4000 0 B literal speech"));
    pump_until(&mut host, |host| {
        host.text.observation().admitted == 1
            && !speech.opened.lock().unwrap().is_empty()
            && egress
                .lock()
                .unwrap()
                .texts
                .iter()
                .any(|text| text == b"M 4000 0 B literal speech")
    });
    assert_eq!(
        speech.opened.lock().unwrap()[0],
        "Node 4,0,0,0 says: B literal speech"
    );
    ingress
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"M 4000 0 A stalled producer"));
    pump_until(&mut host, |host| {
        let observation = host.text.observation();
        observation.admitted == 2 && observation.active == 1 && observation.queued == 0
    });
    host.fixture_reload(config(), clock()).unwrap();
    pump_until(&mut host, |host| {
        host.runtime.status(10)[0].1.retiring.is_none()
    });
    let current = host
        .peers
        .iter()
        .find(|peer| peer.remote == "2000")
        .unwrap()
        .control
        .text_origin();
    assert_ne!(old.station_generation, current.station_generation);
    assert_eq!(old.connection_generation, current.connection_generation);
    // A delayed event from the retired audio generation is inert on both paths.
    host.human_text(
        LOCAL,
        rpt_advanced_core::link::HumanMessage {
            origin: old,
            source: "4000".into(),
            represented_source: None,
            audience: rpt_advanced_core::link::TextAudience::Broadcast,
            body: Arc::from("B stale speech"),
        },
    );
    assert_eq!(host.text.observation().admitted, 0);
    assert!(
        !egress
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text == b"M 4000 0 B stale speech")
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn text_lifecycle_speech_failure_keeps_forwarding_and_logs_no_human_body() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = Host::fixture_start(
        configuration(
            "usb",
            &[(
                Kind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
            )],
        ),
        crate::media::text::tests::preparer(Arc::default()),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    confirmed_voice_tests::attach_text_fixture(&mut host);
    let ingress = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let egress = attach(&mut host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE);
    crate::fixture::ERROR_LOGS.with_borrow_mut(Vec::clear);
    ingress
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"M 4000 0 F failure sensitive human body"));
    pump_until(&mut host, |host| {
        host.text.observation().failures == 1
            && egress
                .lock()
                .unwrap()
                .texts
                .iter()
                .any(|text| text == b"M 4000 0 F failure sensitive human body")
    });
    host.pump(clock()).unwrap();
    let logs = crate::fixture::ERROR_LOGS.with_borrow(|logs| logs.clone());
    assert_eq!(logs.len(), 1);
    assert!(logs[0].1.contains("peer=2000"));
    assert!(logs[0].1.contains("ProcessFailed"));
    assert!(!logs[0].1.contains("sensitive human body"));
    assert!(!logs[0].1.contains("voice.onnx"));
    let origin = host
        .peers
        .iter()
        .find(|peer| peer.remote == "2000")
        .unwrap()
        .control
        .text_origin();
    host.human_text(
        LOCAL,
        rpt_advanced_core::link::HumanMessage {
            origin,
            source: "4000".into(),
            represented_source: None,
            audience: rpt_advanced_core::link::TextAudience::Broadcast,
            body: Arc::from("F failure second body"),
        },
    );
    pump_until(&mut host, |host| host.text.observation().failures == 2);
    host.report_text_failures(clock().now_ms);
    assert_eq!(crate::fixture::ERROR_LOGS.with_borrow(Vec::len), 1);
    assert!(host.peers.iter().all(|peer| !peer.control.ended()));
    assert!(host.fixture_stop(20));
}

#[test]
fn text_lifecycle_host_stream_reaches_local_callback_before_telemetry_is_ready() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = Host::fixture_start(
        configuration(
            "usb",
            &[(
                Kind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
            )],
        ),
        crate::media::text::tests::preparer(Arc::default()),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    confirmed_voice_tests::attach_text_fixture(&mut host);
    let ingress = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    ingress
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"M 4000 0 B immediate incoming speech"));
    pump_until(&mut host, |host| host.text.observation().admitted == 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut heard = false;
    while !heard && Instant::now() < deadline {
        let mut pcm = [0.0; 16];
        let mut generation = owners.1.acquire().unwrap();
        let transmit = generation.state();
        transmit
            .adapter
            .process(
                &mut transmit.controller,
                false,
                &mut pcm,
                rpt_advanced_core::link::SourcePosition::default(),
            )
            .unwrap();
        heard = pcm.contains(&0.5);
        std::thread::yield_now();
    }
    assert!(
        heard,
        "incoming text must use the callback's local bus, not polite telemetry"
    );
    assert!(
        !ingress
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text.starts_with(b"M "))
    );
    lease.lock().unwrap().owners = Some(owners);
    assert!(host.fixture_stop(20));
}

#[test]
fn remote_selection_precedes_the_next_digit_in_one_host_batch() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for asynchronous in [false, true] {
        for (digits, forwarded, muted) in [
            ("*43#5", Some('5'), false),
            ("*43##5#", None, true),
            ("*430", None, false),
        ] {
            let mut host = mapped_host(
                json!({"mute":{"command":"5","protected":false,"action":"rx_mute_toggle","target":"port"}}),
            );
            host.runtime.incoming(LOCAL, "2000", true).unwrap();
            let (io, state) = peer_with_async(48000, asynchronous);
            state.lock().unwrap().continuous_async = true;
            host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock())
                .unwrap();
            pump_until(&mut host, |host| {
                named_peer_ready(host, "2000") && host.runtime.status(10)[0].1.retiring.is_none()
            });
            let _other = attach(&mut host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE);
            // The registered prefix can select a route only when the command terminates.
            state
                .lock()
                .unwrap()
                .input
                .extend(digits.bytes().map(Input::Digit));
            let mut outcomes = Vec::new();
            for _ in 0..100 {
                host.pump(clock()).unwrap();
                outcomes.extend(host.take_operations());
                std::thread::sleep(Duration::from_millis(1));
            }
            if let Some(digit) = forwarded {
                assert!(
                    matches!(outcomes.as_slice(), [(_, DigitOutcome::Operation(operation))]
                    if operation.command.node == "3" && operation.digit == Some(digit)),
                    "{outcomes:?}"
                );
            } else {
                assert!(outcomes.is_empty(), "{outcomes:?}");
            }
            assert_eq!(
                host.runtime
                    .node(LOCAL)
                    .unwrap()
                    .radio_receive_status()
                    .muted,
                muted,
                "{digits}"
            );
            assert!(host.fixture_stop(20));
        }
    }
}

#[test]
fn remote_digits_use_shared_policy_for_polling_and_async_hosts() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for asynchronous in [false, true] {
        let mut host = mapped_host(
            json!({"mute":{"command":"5","protected":false,"action":"rx_mute_toggle","target":"port"}}),
        );
        host.runtime.incoming(LOCAL, "2000", true).unwrap();
        let (io, state) = peer_with_async(48000, asynchronous);
        state.lock().unwrap().continuous_async = true;
        host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock())
            .unwrap();
        pump_until(&mut host, |host| {
            named_peer_ready(host, "2000") && host.runtime.status(10)[0].1.retiring.is_none()
        });
        let other = attach(&mut host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE);
        state.lock().unwrap().input.extend([
            Input::Text(b"D 3000 4000 11 9"),
            Input::Text(b"D 1000 4000 12 5"),
            Input::Text(b"D 1000 4000 13 #"),
        ]);
        pump_until(&mut host, |host| {
            host.runtime
                .node(LOCAL)
                .unwrap()
                .radio_receive_status()
                .muted
                && other
                    .lock()
                    .unwrap()
                    .texts
                    .iter()
                    .any(|text| text == b"D 3000 4000 11 9")
        });
        assert!(
            !state
                .lock()
                .unwrap()
                .texts
                .iter()
                .any(|text| text.starts_with(b"D "))
        );
        assert!(other.lock().unwrap().digits.is_empty());
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn same_device_reload_refreshes_local_ring_without_reopening_radio() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let calls = Mutex::new(native_maintenance::Calls::default());
    let mut host = Host::fixture_start(
        configuration("usb", &[]),
        media(),
        native_maintenance::tracked_services(&calls),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let drops = crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed);
    assert!(host.status_text(LOCAL).unwrap().contains("reserve=0ms"));
    host.fixture_reload(
        configuration(
            "usb",
            &[
                (
                    Kind::RxSignaling,
                    "",
                    json!({"timing":{"squelch_delay_ms":20}}),
                ),
                (
                    Kind::Radio,
                    "",
                    json!({"timing":{"status_snapshot_interval_ms":1}}),
                ),
            ],
        ),
        clock(),
    )
    .unwrap();
    pump_until(&mut host, |host| {
        host.runtime.status(10)[0].1.retiring.is_none()
    });
    let status = host.status_text(LOCAL).unwrap();
    assert!(
        status.contains("reserve=20ms target=20ms configured-delay=20ms"),
        "{status}"
    );
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed),
        drops,
        "same-device settings must preserve the active hardware stream"
    );
    assert!(host.fixture_stop(10));
}

#[test]
fn local_ring_reload_retains_update_until_worker_can_accept_it() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let initial = host.runtime.status(10)[0].1.active.unwrap();
    {
        let mut lease = host.leases[0].1.lock().unwrap();
        assert!(
            lease
                .worker
                .as_mut()
                .unwrap()
                .update_local_ring(initial, LocalRingUpdate::prepare(0).unwrap())
                .is_none()
        );
    }
    host.fixture_reload(
        configuration(
            "usb",
            &[(
                Kind::RxSignaling,
                "",
                json!({"timing":{"squelch_delay_ms":20}}),
            )],
        ),
        clock(),
    )
    .unwrap();
    let active = host.runtime.status(10)[0].1.active.unwrap();
    let control = host.runtime.adapter_control_mut(LOCAL, active).unwrap();
    assert!(control.awaiting_local);
    assert!(control.local_update.is_some());

    assert!(host.leases[0].1.lock().unwrap().quiesce());
    host.pump(clock()).unwrap();
    let control = host.runtime.adapter_control_mut(LOCAL, active).unwrap();
    assert!(control.awaiting_local);
    assert!(control.local_update.is_some());
    assert!(host.fixture_stop(20));
}

#[test]
fn failed_local_ring_reload_preserves_the_active_configuration() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let generation = host.runtime.status(10)[0].1.active;
    let drops = crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed);
    // The fixed local ring holds 300 ms, so this candidate cannot be prepared.
    assert!(
        host.fixture_reload(
            configuration(
                "usb",
                &[(
                    Kind::RxSignaling,
                    "",
                    json!({"timing":{"squelch_delay_ms":301}})
                )]
            ),
            clock()
        )
        .is_err()
    );
    assert_eq!(host.runtime.status(10)[0].1.active, generation);
    assert!(
        host.status_text(LOCAL)
            .unwrap()
            .contains("reserve=0ms target=0ms configured-delay=0ms")
    );
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed),
        drops
    );
    assert!(host.fixture_stop(10));
}

#[test]
fn egress_admission_host_reservation_failure_preserves_running_generation() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let generation = host.runtime.status(10)[0].1.active;
    let mut probe = Vec::<PeerOwner>::new();
    probe.try_reserve(1).unwrap();
    let bytes = probe.capacity() * std::mem::size_of::<PeerOwner>();
    let (io, state) = peer(48000);
    let result = crate::fixture::fail_allocation(bytes, || {
        host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock())
    });
    assert_eq!(result, Err(RuntimeError::Preparation));
    assert_eq!(host.runtime.status(10)[0].1.active, generation);
    assert!(host.peers.is_empty());
    assert_eq!(state.lock().unwrap().drops, 1);
    assert!(state.lock().unwrap().bound_radio.is_none());
    assert!(host.fixture_stop(20));
}

#[test]
fn parrot_live_state_effect_needs_no_external_host_action() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    assert!(
        host.immediate(LOCAL, LinkEffect::ParrotEnabled(true), clock())
            .is_ok()
    );
}

pub(super) fn pump_until(host: &mut Host, mut condition: impl FnMut(&mut Host) -> bool) {
    for _ in 0..200 {
        host.pump(clock()).unwrap();
        if condition(host) {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("host did not reach expected state");
}
fn named_peer_ready(host: &Host, remote: &str) -> bool {
    host.peers.iter().any(|peer| {
        peer.local == LOCAL
            && peer.remote == remote
            && peer.control.owner_thread().is_some()
            && peer
                .control
                .snapshot()
                .is_ok_and(|snapshot| !snapshot.ended)
    })
}
fn operation(action: LinkAction, remote: &str) -> DigitOperation {
    DigitOperation::new(
        Command {
            action,
            node: remote.into(),
        },
        None,
    )
}
fn attach(
    host: &mut Host,
    remote: &str,
    action: LinkAction,
    mode: Mode,
) -> Arc<Mutex<crate::link::session::tests::State>> {
    attach_at_rate(host, remote, action, mode, 48_000)
}

fn attach_at_rate(
    host: &mut Host,
    remote: &str,
    action: LinkAction,
    mode: Mode,
    codec_rate: u32,
) -> Arc<Mutex<crate::link::session::tests::State>> {
    let effect = host
        .runtime
        .command(LOCAL, operation(action, remote), clock(), false)
        .unwrap();
    let LinkEffect::Connect(attempt) = effect else {
        panic!("expected a new dial");
    };
    assert!(
        host.runtime
            .finish_connect(LOCAL, attempt, true, clock())
            .unwrap()
    );
    let (io, state) = peer(codec_rate);
    host.attach_peer(LOCAL, remote, mode, io, clock()).unwrap();
    pump_until(host, |host| {
        named_peer_ready(host, remote)
            && host.peers.iter().all(|peer| {
                peer.control
                    .snapshot()
                    .is_ok_and(|snapshot| !snapshot.ended)
            })
            && host
                .runtime
                .status(clock().now_ms)
                .iter()
                .any(|(node, status)| {
                    node == LOCAL && status.active.is_some() && status.retiring.is_none()
                })
    });
    state
}

fn render_queued_telemetry(host: &mut Host, owners: &mut AudioOwners) -> bool {
    let mut heard = false;
    for block in 0..1024_u64 {
        let mut audio = [0.0; 960];
        owners
            .0
            .acquire()
            .unwrap()
            .state()
            .process(false, &mut audio, block * 20);
        let mut generation = owners.1.acquire().unwrap();
        let transmit = generation.state();
        let keyed = transmit
            .adapter
            .process(
                &mut transmit.controller,
                false,
                &mut audio,
                rpt_advanced_core::link::SourcePosition::default(),
            )
            .unwrap();
        drop(generation);
        heard |= audio.iter().any(|sample| *sample != 0.0);
        host.pump(clock()).unwrap();
        if heard && !keyed {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn scheduled_and_manual_messages_share_streaming_and_cancel_in_both_hosts() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // The calendar provider evaluates the UTC epoch and its local civil projection together.
    let clock = || RuntimeClock {
        wall_seconds: 1_893_488_823,
        ..clock()
    };
    for device in ["native-cm119", "RadioPlus/1000"] {
        let mut host = Host::fixture_start(
            configuration(device,&[
                (Kind::TxSignaling,"",json!({"ptt":{"timing":{"hang_ms":0}}})),
                (Kind::RxSignaling,"",json!({"timing":{"kerchunk_max_ms":0}})),
                (Kind::Message,"report",json!({"content":"{ attention } { call-id }","dtmf_id":"9"})),
                (Kind::Message,"attention",json!({"tone":{"sequence":"600/5000"}})),
                (Kind::Message,"call-id",json!({"morse":{"text":"E"}})),
                (Kind::Macro,"speak",json!({"actions":[{"action":"message","message":"{ report }","destination":"local"}]})),
                (Kind::Event,"first-report",json!({"start":{"at":"every day at 09:07 in UTC","macro":"speak"}})),
                (Kind::Event,"next-report",json!({"start":{"at":"every day at 09:08 in UTC","macro":"speak"}})),
            ]),
            media(), services(), Instant::now(), clock(),
        ).unwrap();
        let lease = Arc::clone(&host.leases[0].1);
        assert!(lease.lock().unwrap().quiesce());
        let mut owners = lease.lock().unwrap().owners.take().unwrap();
        for origin in ["scheduler", "management", "DTMF selector"] {
            match origin {
                "scheduler" => {
                    let Some((effect, receipt)) =
                        host.runtime.advance_commands(LOCAL, clock()).unwrap()
                    else {
                        panic!("due scheduled message")
                    };
                    host.immediate(LOCAL, effect, clock()).unwrap();
                    receipt.settle(true);
                }
                "management" => play_message(&mut host, "report"),
                _ => {
                    let effect = host
                        .command(LOCAL, operation(LinkAction::Message, "9"), clock())
                        .unwrap();
                    assert!(matches!(effect, LinkEffect::Message { .. }));
                    host.immediate(LOCAL, effect, clock()).unwrap();
                }
            }
            let mut heard = false;
            for _ in 0..1000 {
                let mut output = [0.0; 48];
                owners
                    .1
                    .acquire()
                    .unwrap()
                    .state()
                    .controller
                    .process_audio(false, false, &[], &mut output);
                host.pump(clock()).unwrap();
                if output.iter().any(|sample| *sample != 0.0) {
                    heard = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(
                heard,
                "real shared producer must render {device} from {origin}"
            );
            let effect = host
                .runtime
                .command(
                    LOCAL,
                    operation(LinkAction::CancelMessage, ""),
                    clock(),
                    false,
                )
                .unwrap();
            host.immediate(LOCAL, effect, clock()).unwrap();
            let mut after = [0.0; 3000];
            let keyed = owners
                .1
                .acquire()
                .unwrap()
                .state()
                .controller
                .process_audio(false, false, &[], &mut after);
            assert!(
                !keyed && after.iter().all(|sample| *sample == 0.0),
                "cancel must remove unread producer PCM, {device}"
            );
            host.pump(clock()).unwrap();
            assert!(
                host.runtime
                    .advance_commands(LOCAL, clock())
                    .unwrap()
                    .is_none()
            );
        }
        let mut next = clock();
        next.civil = Some((
            rpt_advanced_core::schedule::CivilTime::new(
                2030,
                1,
                1,
                rpt_advanced_core::schedule::Weekday::Tuesday,
                9,
                8,
            )
            .unwrap(),
            0,
        ));
        next.now_ms += 57_000;
        next.wall_seconds += 57;
        assert!(
            host.runtime
                .advance_commands(LOCAL, next)
                .unwrap()
                .is_some(),
            "manual playback cannot consume the next clock occurrence"
        );
        lease.lock().unwrap().owners = Some(owners);
        assert!(host.fixture_stop(30));
    }
}

#[test]
fn composition_shared_host_pump_preserves_receive_interruption() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // Both composition hosts hand the same prepared program to this shared product.
    for (device, local) in [("native-cm119", true), ("RadioPlus/1000", false)] {
        let config = configuration(
            device,
            &[
                (
                    Kind::RxSignaling,
                    "",
                    json!({"timing":{"kerchunk_max_ms":0}}),
                ),
                (
                    Kind::Message,
                    "attention",
                    json!({"tone":{"sequence":"600/1000"}}),
                ),
                (
                    Kind::Message,
                    "notice",
                    json!({"content":"{ attention } { call-id }","dtmf_id":"1"}),
                ),
                (Kind::Message, "call-id", json!({"morse":{"text":"E"}})),
            ],
        );
        let mut host =
            Host::fixture_start(config, media(), services(), Instant::now(), clock()).unwrap();
        let lease = Arc::clone(&host.leases[0].1);
        assert!(lease.lock().unwrap().quiesce());
        let mut owners = lease.lock().unwrap().owners.take().unwrap();
        play_message(&mut host, "notice");
        let mut heard_primary = false;
        for _ in 0..1000 {
            let mut audio = [0.0; 48];
            owners
                .1
                .acquire()
                .unwrap()
                .state()
                .controller
                .process_audio(false, false, &[], &mut audio);
            host.pump(clock()).unwrap();
            if audio.iter().any(|sample| *sample != 0.0) {
                heard_primary = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(heard_primary);
        // The receive edge cancels a one-second attention segment. Its full Morse
        // replacement must finish far sooner, even after receive falls again.
        owners
            .1
            .acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(local, !local, &[], &mut [0.0; 48]);
        let mut heard_morse = false;
        let mut finished = false;
        let mut audible = 0;
        for _ in 0..1000 {
            let mut audio = [0.0; 48];
            let keyed = owners
                .1
                .acquire()
                .unwrap()
                .state()
                .controller
                .process_audio(false, false, &[], &mut audio);
            audible += audio.iter().filter(|sample| **sample != 0.0).count();
            heard_morse |= audible != 0;
            host.pump(clock()).unwrap();
            if heard_morse && !keyed {
                finished = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            finished && audible < 10_000,
            "primary must not resume: {device}, audible={audible}"
        );
        lease.lock().unwrap().owners = Some(owners);
        assert!(host.fixture_stop(30));
    }
}

#[test]
fn peer_attach_and_detach_queue_lifecycle_telemetry() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();

    assert!(render_queued_telemetry(&mut host, &mut owners));

    let effect = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::Disconnect, "2000"),
            clock(),
            false,
        )
        .unwrap();
    host.immediate(LOCAL, effect, clock()).unwrap();
    assert!(render_queued_telemetry(&mut host, &mut owners));

    lease.lock().unwrap().owners = Some(owners);
    assert!(host.fixture_stop(30));
}

#[test]
fn peer_sessions_share_one_io_owner_outside_the_control_pump() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    attach(&mut host, "2001", LinkAction::Transceive, Mode::TRANSCEIVE);
    pump_until(&mut host, |host| {
        host.peers
            .iter()
            .all(|peer| peer.control.owner_thread().is_some())
    });
    let owners: Vec<_> = host
        .peers
        .iter()
        .map(|peer| peer.control.owner_thread().unwrap())
        .collect();
    assert!(owners.iter().all(|owner| *owner == owners[0]));
    assert_ne!(owners[0], std::thread::current().id());
    assert!(host.fixture_stop(30));
}

#[test]
fn blocked_peer_io_does_not_block_control_pump() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let state = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let pause = Arc::new(Barrier::new(2));
    state.lock().unwrap().pause = Some(Arc::clone(&pause));
    let release = std::thread::spawn(move || {
        pause.wait();
        std::thread::sleep(Duration::from_millis(100));
        pause.wait();
    });

    let started = Instant::now();
    host.pump(clock()).unwrap();
    let elapsed = started.elapsed();
    release.join().unwrap();
    assert!(elapsed < Duration::from_millis(50), "pump took {elapsed:?}");
    assert!(host.fixture_stop(30));
}

#[test]
fn status_reports_cached_peer_jitter_and_ingress_metrics() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let effect = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::Transceive, "2000"),
            clock(),
            false,
        )
        .unwrap();
    let LinkEffect::Connect(attempt) = effect else {
        panic!("expected a new dial");
    };
    assert!(
        host.runtime
            .finish_connect(LOCAL, attempt, true, clock())
            .unwrap()
    );
    let (io, state) = peer_with_async(48000, true);
    host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock())
        .unwrap();
    pump_until(&mut host, |host| {
        host.peers.iter().any(|peer| {
            peer.control
                .snapshot()
                .is_ok_and(|snapshot| snapshot.peer.is_some())
        })
    });
    let status = host.status_text(LOCAL).unwrap();
    assert!(
        status.contains("jitter delay=10ms buffered-span=13ms queued=3"),
        "{status}"
    );
    assert!(status.contains("missing-samples=160 insertion-samples=80"));
    assert!(status.contains("overload-drops=5 overload-span-samples=800"));
    assert!(status.contains("ingress-queued=7/64 ingress-overflow-drops=6"));
    assert!(status.contains(
        "egress datagrams=10 socket-blocked=2 reliable-retries=1 reliable-pending=3 reply-pending=0"
    ));
    assert!(status.contains("media accepted=0 blocked=0 expired-native-samples=0"));
    assert_eq!(state.lock().unwrap().observe_calls, 1);
    assert!(host.fixture_stop(20));
}

#[test]
fn peers_survive_reload_route_events_and_detach_before_generation_reclamation() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = mapped_host(
        json!({"mute":{"command":"*AB","protected":false,"action":"rx_mute_toggle","target":"peer"}}),
    );
    assert!(host.status_text(LOCAL).unwrap().contains("no active links"));
    let local = host.status_text(LOCAL).unwrap();
    assert!(
        local.contains("local-rx:"),
        "status must identify the local receive ring"
    );
    assert!(local.contains("reset-failures=0"));
    assert!(local.contains("pending-reset-dropped=0"));
    assert!(matches!(
        host.status_text("missing"),
        Err(RuntimeError::MissingNode)
    ));
    assert_eq!(
        asl_route(&host, "2000", Some("127.0.0.1")).unwrap(),
        "radio@127.0.0.1:4569/2000"
    );
    assert!(matches!(
        host.lookup("missing", "2000", None),
        Err(RuntimeError::MissingNode)
    ));
    let state = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });
    assert!(
        host.status_text(LOCAL)
            .unwrap()
            .contains("2000: transceive")
    );
    host.immediate(
        LOCAL,
        LinkEffect::Text(vec![("2000".into(), "L T3000".into())]),
        clock(),
    )
    .unwrap();
    host.immediate(
        LOCAL,
        LinkEffect::ForwardDigits(vec![("2000".into(), "D 2000 1000 1 5".into())]),
        clock(),
    )
    .unwrap();
    host.immediate(LOCAL, LinkEffect::None, clock()).unwrap();
    let response = LinkEffect::OperatorResponse(Box::new(LinkEffect::None));
    let nested = LinkEffect::OperatorResponse(Box::new(response));
    assert_eq!(
        host.immediate(LOCAL, nested, clock()),
        Err(RuntimeError::Rejected)
    );
    host.immediate(LOCAL, LinkEffect::SelectedRemote, clock())
        .unwrap();
    state.lock().unwrap().input.extend([
        Input::Text(b"invalid"),
        Input::Text(b"L T3000"),
        Input::Digit(b'*'),
        Input::Digit(b'A'),
        Input::Digit(b'B'),
        Input::Digit(b'2'),
        Input::Digit(b'0'),
        Input::Digit(b'0'),
        Input::Digit(b'0'),
        Input::Digit(b'#'),
    ]);
    let source = host.peers[0].control.reply_target();
    pump_until(&mut host, |_| source.rx_muted());
    assert!(
        !host
            .runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .muted
    );
    assert!(host.take_operations().is_empty());
    assert!(host.status_text(LOCAL).unwrap().contains("3000"));
    let guard = state.lock().unwrap();
    assert!(guard.texts.iter().any(|text| text == b"D 2000 1000 1 5"));
    assert!(guard.digits.is_empty());
    drop(guard);
    host.runtime.digit(
        LOCAL,
        DigitEvent::Digit {
            digit: '*',
            now_ms: 10,
        },
    );
    host.lost_digits();
    host.fixture_reload(
        configuration(
            "usb",
            &[(Kind::Allstarlink, "", json!({"callsign":"W1NEW"}))],
        ),
        clock(),
    )
    .unwrap();
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });
    assert_eq!(state.lock().unwrap().drops, 0);
    for action in [
        LinkAction::Status,
        LinkAction::FullStatus,
        LinkAction::LastKeyed,
        LinkAction::Time,
    ] {
        host.immediate(LOCAL, LinkEffect::Telemetry(action, None), clock())
            .unwrap();
    }
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!!DISCONNECT!!"));
    pump_until(&mut host, |host| host.peers.is_empty());
    pump_until(&mut host, |_| state.lock().unwrap().drops == 1);
    assert_eq!(state.lock().unwrap().drops, 1);
    assert!(host.status_text(LOCAL).unwrap().contains("no active links"));
    assert!(host.fixture_stop(20));
}

#[test]
fn status_reports_modes_permanent_retries_and_failed_resource_preparation() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    for (remote, action, mode, expected) in [
        ("2000", LinkAction::Monitor, Mode::MONITOR, "monitor"),
        (
            "3000",
            LinkAction::PermanentLocalMonitor,
            Mode::LOCAL_MONITOR,
            "local-monitor (permanent)",
        ),
    ] {
        attach(&mut host, remote, action, mode);
        pump_until(&mut host, |host| {
            host.runtime
                .status(10)
                .iter()
                .all(|(_, status)| status.retiring.is_none())
        });
        assert!(
            host.status_text(LOCAL)
                .unwrap()
                .contains(&format!("{remote}: {expected}"))
        );
    }
    let effect = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::PermanentTransceive, "4000"),
            clock(),
            false,
        )
        .unwrap();
    let LinkEffect::Connect(attempt) = effect else {
        panic!("expected dial");
    };
    assert!(
        !host
            .runtime
            .finish_connect(LOCAL, attempt, false, clock())
            .unwrap()
    );
    assert!(host.status_text(LOCAL).unwrap().contains("(retrying)"));
    let effect = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::DisconnectPermanentAll, ""),
            clock(),
            false,
        )
        .unwrap();
    host.immediate(LOCAL, effect, clock()).unwrap();
    assert!(host.status_text(LOCAL).unwrap().contains("(paused)"));
    assert!(
        host.immediate(
            LOCAL,
            LinkEffect::ForwardDigits(vec![("missing".into(), "D 3000 1000 1 1".into())]),
            clock()
        )
        .is_err()
    );
    assert!(host.text(LOCAL, "missing", "L", false).is_err());
    assert!(host.refresh("missing", clock()).is_err());
    let (io, state) = peer(0);
    assert!(
        host.attach_peer(LOCAL, "5000", Mode::TRANSCEIVE, io, clock())
            .is_err()
    );
    assert_eq!(state.lock().unwrap().drops, 1);
    let (io, state) = peer(48000);
    assert!(
        host.attach_peer("missing", "5000", Mode::TRANSCEIVE, io, clock())
            .is_err()
    );
    assert_eq!(state.lock().unwrap().drops, 1);
    assert!(host.fixture_stop(30));
}

#[test]
fn host_audio_owner_publishes_one_configured_group_winner_to_status() {
    use std::num::NonZeroUsize;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let config = configuration(
        "usb",
        &[(
            Kind::PermanentGroup,
            "network",
            json!({"remote_node":["2000","3000"], "group_name":"Network"}),
        )],
    );
    let mut host =
        Host::fixture_start(config, media(), services(), Instant::now(), clock()).unwrap();
    let mut states = Vec::new();
    for (index, remote) in ["2000", "3000"].into_iter().enumerate() {
        host.runtime.incoming(LOCAL, remote, true).unwrap();
        let (io, state) = peer(48000);
        host.attach_peer(LOCAL, remote, Mode::TRANSCEIVE, io, clock())
            .unwrap();
        states.push(state);
        let expected = &["2000", "3000"][..=index];
        pump_until(&mut host, |host| {
            expected.iter().all(|remote| named_peer_ready(host, remote))
                && host.runtime.status(10).iter().any(|(node, status)| {
                    node == LOCAL && status.active.is_some() && status.retiring.is_none()
                })
        });
    }
    let selection = host
        .peers
        .iter()
        .find(|peer| peer.remote == "2000")
        .and_then(|peer| peer.group.as_ref())
        .expect("configured group member is published")
        .selection()
        .clone();

    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    let mut audio = [0.0; 960];
    owners
        .0
        .acquire()
        .unwrap()
        .state()
        .process(false, &mut audio, 0);
    assert_eq!(selection.active(), NonZeroUsize::new(1));
    let status = host.status_text(LOCAL).unwrap();
    assert!(status.contains("2000: transceive"));
    assert!(status.contains("3000: monitor"));

    lease.lock().unwrap().owners = Some(owners);
    assert!(host.fixture_stop(30));
    drop(states);
}

#[test]
fn reload_handoff_rolls_back_failed_open_and_releases_removed_devices() {
    fn reload_after_busy(
        host: &mut Host,
        make: impl Fn() -> PreparedConfiguration,
    ) -> Result<(), RuntimeError> {
        let mut outcome = None;
        pump_until(host, |host| match host.fixture_reload(make(), clock()) {
            Err(RuntimeError::Busy) => false,
            result => {
                outcome = Some(result);
                true
            }
        });
        outcome.expect("reload produced a non-Busy result")
    }

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    reload_after_busy(&mut host, || {
        configuration(
            "usb2",
            &[(Kind::Allstarlink, "", json!({"lookup_method":"dns"}))],
        )
    })
    .unwrap();
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });
    assert_eq!(
        asl_route(&host, "2000", None).unwrap(),
        "radio@127.0.0.1:4569/2000"
    );
    let revision = host.runtime.revision();
    crate::fixture::RADIO_OPEN_RESULT.store(1, std::sync::atomic::Ordering::Release);
    assert_eq!(
        reload_after_busy(&mut host, || configuration(
            "usb3",
            &[(Kind::Allstarlink, "", json!({"lookup_method":"file"}))]
        )),
        Err(RuntimeError::Device)
    );
    assert_eq!(
        crate::fixture::RADIO_OPEN_RESULT.load(std::sync::atomic::Ordering::Acquire),
        0
    );
    assert_eq!(host.runtime.revision(), revision);
    reload_after_busy(&mut host, || {
        configuration(
            "usb2",
            &[(Kind::Allstarlink, "", json!({"lookup_method":"file"}))],
        )
    })
    .unwrap();
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });
    assert_eq!(
        asl_route(&host, "2000", None).unwrap(),
        "radio@127.0.0.1:4569/2000"
    );
    reload_after_busy(&mut host, || stations(&[], &[])).unwrap();
    assert!(host.runtime.node_names().is_empty());
    pump_until(&mut host, |host| host.runtime.status(40).is_empty());
    assert!(host.media_workers.is_empty());
    assert!(host.fixture_stop(40));
    assert!(host.leases.is_empty());
}

#[test]
fn egress_retirement_waits_for_dispatch_and_redirect() {
    struct Resume(Arc<std::sync::Barrier>);
    impl Drop for Resume {
        fn drop(&mut self) {
            self.0.wait();
        }
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let state = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });
    let pause = Arc::new(std::sync::Barrier::new(2));
    state.lock().unwrap().pause = Some(pause.clone());
    pause.wait();
    let resume = Resume(pause);
    for _ in 0..64 {
        host.peers[0]
            .control
            .send(PeerCommand::Text {
                text: c"D 2000 1000 1 1".into(),
                advisory: false,
            })
            .ok()
            .unwrap();
    }
    assert!(host.text(LOCAL, "2000", "\0", false).is_err());
    assert!(host.text(LOCAL, "2000", "L", false).is_err());
    assert!(
        host.immediate(
            LOCAL,
            LinkEffect::ForwardDigits(vec![("2000".into(), "D 2000 1000 1 2".into())]),
            clock()
        )
        .is_err()
    );
    host.fixture_reload(
        configuration(
            "usb",
            &[(Kind::Allstarlink, "", json!({"callsign":"W1NEW"}))],
        ),
        clock(),
    )
    .unwrap();
    let active = host.runtime.status(10)[0].1.active.unwrap();
    assert_eq!(
        host.runtime
            .adapter_control_mut(LOCAL, active)
            .unwrap()
            .redirects
            .len(),
        1
    );
    let retiring = host.runtime.status(10)[0].1.retiring.unwrap();
    pump_until(&mut host, |host| {
        host.runtime
            .adapter_control_mut(LOCAL, retiring)
            .unwrap()
            .dispatcher
            .is_quiescent()
    });
    assert_eq!(
        host.runtime.status(10)[0].1.retiring,
        Some(retiring),
        "dispatcher quiescence cannot bypass the blocked peer's redirect acknowledgment"
    );
    drop(resume);
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });

    // Direct publication needs quiescent audio; retain the peer owner for its pending ack.
    assert!(host.leases[0].1.lock().unwrap().quiesce());
    let candidate = prepared(
        LOCAL,
        host.runtime.settings(LOCAL).unwrap(),
        StationPeers {
            links: &host.peers,
            calls: Some(&host.phone_calls),
            applications: &[],
        },
        media_worker(&mut host.media_workers, LOCAL).unwrap(),
        &mut host.text,
        host.services,
        StationAudio::Modular(host.radio_preparation.active_plan(LOCAL).unwrap()),
    )
    .unwrap();
    host.runtime.replace_adapter(LOCAL, candidate, 11).unwrap();
    host.reject_peer(LOCAL, "2000", 12);
    pump_until(&mut host, |_| state.lock().unwrap().drops == 1);
    assert_eq!(state.lock().unwrap().drops, 1);
    host.reject_peer(LOCAL, "missing", 12);
    assert!(host.fixture_stop(13));
}

#[test]
fn remote_hangup_before_redirect_ack_does_not_restore_retired_ingress() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let state = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);

    // Publish the new adapter, then drive its pending redirect without draining
    // the peer's control events. The first Host poll must see the hangup as well.
    assert!(host.leases[0].1.lock().unwrap().quiesce());
    assert!(host.try_refresh(LOCAL, clock()).unwrap());
    let active = host.runtime.status(clock().now_ms)[0].1.active.unwrap();
    let generation = host.runtime.adapter_control_mut(LOCAL, active).unwrap();
    let (connection, command) = generation.redirects.pop().unwrap();
    let [(expected, observer)] = generation.awaiting.as_slice() else {
        panic!("one live peer must have one expected redirect");
    };
    assert_eq!(connection, *expected);
    let redirected = observer.signals().reply_target();

    let peer = &mut host.peers[0].control;
    assert_eq!(peer.connection_generation(), connection);
    peer.send(command).ok().unwrap();
    let marker = c"D 2000 1000 512 6";
    peer.send(PeerCommand::Text {
        text: marker.into(),
        advisory: false,
    })
    .ok()
    .unwrap();
    // Commands execute in order: seeing the following text means the redirect
    // acknowledgment has already reached Host's queue.
    let deadline = Instant::now() + Duration::from_secs(3);
    while !state
        .lock()
        .unwrap()
        .texts
        .iter()
        .any(|text| text == marker.to_bytes())
    {
        assert!(
            Instant::now() < deadline,
            "redirect acknowledgment not queued"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!redirected.ended());
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!!DISCONNECT!!"));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !peer.remote_hung_up() || !redirected.ended() {
        assert!(Instant::now() < deadline, "peer hangup not observed");
        std::thread::sleep(Duration::from_millis(1));
    }

    // A stale attempt to attach this ended receipt would make pump return Stale.
    host.pump(clock()).unwrap();
    assert!(host.peers.is_empty());
    assert!(
        host.runtime
            .adapter_control_mut(LOCAL, active)
            .unwrap()
            .awaiting
            .is_empty()
    );
    assert!(host.status_text(LOCAL).unwrap().contains("no active links"));
    assert!(host.fixture_stop(20));
}

#[test]
fn withdrawn_peer_clears_a_queued_redirect_and_acknowledgment() {
    struct Resume(Arc<Barrier>);
    impl Drop for Resume {
        fn drop(&mut self) {
            self.0.wait();
        }
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let state = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let pause = Arc::new(Barrier::new(2));
    state.lock().unwrap().pause = Some(pause.clone());
    pause.wait();
    let resume = Resume(pause);
    for _ in 0..64 {
        host.peers[0]
            .control
            .send(PeerCommand::Text {
                text: c"D 2000 1000 1 1".into(),
                advisory: false,
            })
            .ok()
            .unwrap();
    }
    host.fixture_reload(
        configuration(
            "usb",
            &[(Kind::Allstarlink, "", json!({"callsign":"W1NEW"}))],
        ),
        clock(),
    )
    .unwrap();
    let active = host.runtime.status(10)[0].1.active.unwrap();
    assert_eq!(
        host.runtime
            .adapter_control_mut(LOCAL, active)
            .unwrap()
            .redirects
            .len(),
        1
    );
    host.reject_peer(LOCAL, "2000", 12);
    host.pump(clock()).unwrap();
    let control = host.runtime.adapter_control_mut(LOCAL, active).unwrap();
    assert!(control.redirects.is_empty());
    assert!(control.awaiting.is_empty());
    drop(resume);
    assert!(host.fixture_stop(13));
    assert_eq!(state.lock().unwrap().drops, 1);
}

#[test]
fn ended_ingress_is_omitted_and_unknown_peer_events_do_not_change_routes() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let state = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });
    host.runtime.node(LOCAL).unwrap().links().ended("2000");
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"K? * 3000 0 0"));
    std::thread::sleep(Duration::from_millis(5));
    host.pump(clock()).unwrap();
    host.peers[0].control.stop();
    let candidate = prepared(
        LOCAL,
        host.runtime.settings(LOCAL).unwrap(),
        StationPeers {
            links: &host.peers,
            calls: Some(&host.phone_calls),
            applications: &[],
        },
        media_worker(&mut host.media_workers, LOCAL).unwrap(),
        &mut host.text,
        host.services,
        StationAudio::Modular(host.radio_preparation.active_plan(LOCAL).unwrap()),
    )
    .unwrap();
    assert!(candidate.control.redirects.is_empty());
    host.pump(clock()).unwrap();
    assert!(host.peers.is_empty());
    assert!(host.fixture_stop(20));
}

#[test]
fn new_node_reload_and_missing_or_busy_operations_leave_live_owners_intact() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = Host::fixture_start(
        stations(&[], &[]),
        media(),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    host.fixture_reload(
        stations(
            &[
                (LOCAL, "1000", "usb", json!({})),
                (SECOND_LOCAL, "2000", "usb2", json!({})),
            ],
            &[],
        ),
        clock(),
    )
    .unwrap();
    let effect = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::Transceive, "2000"),
            clock(),
            false,
        )
        .unwrap();
    assert!(host.immediate(LOCAL, effect, clock()).is_err());
    let first = attach(&mut host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let (io, second) = peer(48000);
    host.runtime.incoming(SECOND_LOCAL, "3000", true).unwrap();
    host.attach_peer(SECOND_LOCAL, "3000", Mode::TRANSCEIVE, io, clock())
        .unwrap();
    host.immediate(
        SECOND_LOCAL,
        LinkEffect::ForwardDigits(vec![("3000".into(), "D 3000 2000 1 9".into())]),
        clock(),
    )
    .unwrap();
    host.text(SECOND_LOCAL, "3000", "L", false).unwrap();
    assert!(
        host.status_text(SECOND_LOCAL)
            .unwrap()
            .contains("3000: transceive")
    );
    pump_until(&mut host, |_| {
        second
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text.starts_with(b"D "))
    });
    let first_state = first.lock().unwrap();
    let second_state = second.lock().unwrap();
    assert!(!first_state.texts.iter().any(|text| text.starts_with(b"D ")));
    assert!(
        second_state
            .texts
            .iter()
            .any(|text| text == b"D 3000 2000 1 9")
    );
    assert!(second_state.digits.is_empty());
    drop(second_state);
    drop(first_state);
    host.reject_peer(SECOND_LOCAL, "3000", 15);
    pump_until(&mut host, |_| second.lock().unwrap().drops == 1);
    assert_eq!(second.lock().unwrap().drops, 1);
    assert_eq!(first.lock().unwrap().drops, 0);
    assert!(host.refresh("missing", clock()).is_err());
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });
    host.fixture_reload(stations(&[], &[]), clock()).unwrap();
    assert!(host.peers.is_empty());
    assert!(host.fixture_stop(20));
}

#[test]
fn device_handoff_retains_unique_owners_and_refuses_failed_or_duplicate_open() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut first = host();
    let mut second = host();
    let first_lease = first.leases[0].1.clone();
    let second_lease = second.leases[0].1.clone();
    let settings = GenerationSettings {
        node: LOCAL.into(),
        device: "usb".into(),
        receive_maximum: MAXIMUM_FRAMES,
        transmit_maximum: MAXIMUM_FRAMES,
        squelch_delay_ms: 0,
        status_snapshot_interval_ms: 50,
    };
    let mut device = Device {
        lease: first_lease.clone(),
        name: LOCAL.into(),
        services: services(),
    };
    assert!(!device.open(&settings));
    assert!(device.quiesce());
    assert!(!device.open(&settings));
    let owners = first_lease.lock().unwrap().owners.take().unwrap();
    assert!(!first_lease.lock().unwrap().attach(owners));
    device.close();
    #[cfg(target_os = "linux")]
    {
        let port = LOCAL.parse().unwrap();
        let revision = first.radio_preparation.revision.clone().unwrap();
        assert!(first.modular_revision_matches(&revision));
        let generation = first.runtime.node(LOCAL).unwrap().command_work().unwrap();
        assert!(generation.is_current());
        {
            let owner = first_lease.lock().unwrap();
            assert!(!owner.quiesced && !owner.quiescing);
            assert!(owner.worker.is_none());
            assert!(owner.binding.active.is_some());
        }
        // The configured generation can still answer logical status while
        // the closed physical worker supplies no current radio observations.
        let owners = [(port, generation.id())].into();
        let status = first.live_domain(&owners, clock()).unwrap();
        let station = &status.ports[&port];
        assert!(station.receiver.is_some());
        assert!(station.physical_status.is_none());
        assert!(station.physical_transmit.is_none());
        assert!(station.receive_sample_ms.is_none());
        assert!(station.status_meters.iter().all(Option::is_none));
        assert!(matches!(
            first.begin_radio_preview(port, revision, generation.id(), None),
            Err(RuntimeError::Busy)
        ));
        assert!(!first_lease.lock().unwrap().binding.preview.occupied());
    }
    // Publication consumed the candidate. Closing the radio does not stage another binding.
    assert_eq!(device.poll_finish_update(false), Err(RuntimeError::Restore));
    assert!(!device.open(&settings));
    {
        let mut lease = first_lease.lock().unwrap();
        assert!(lease.worker.is_none());
        lease.binding.next = lease.binding.active.clone();
    }
    assert!(device.open(&settings));
    {
        let mut lease = second_lease.lock().unwrap();
        assert!(lease.quiesce());
        let owners = lease.owners.take().unwrap();
        assert!(!first_lease.lock().unwrap().attach(owners));
        lease.owners = first_lease.lock().unwrap().owners.take();
    }
    assert!(first.fixture_stop(10));
    assert!(second.fixture_stop(10));

    let lease = Arc::new(Mutex::new(Lease {
        #[cfg(target_os = "linux")]
        binding: native::LeaseBindings {
            next: Some(Arc::new(crate::fixture::station::binding(services()))),
            ..Default::default()
        },
        maintenance: None,
        quiesced: false,
        quiescing: false,
        owners: None,
        worker: None,
        epoch: Instant::now(),
        status: Default::default(),
    }));
    let mut device = Device {
        lease: lease.clone(),
        name: LOCAL.into(),
        services: services(),
    };
    RadioWorker::fail_next_for_test(crate::worker::TestFailure::Prepare);
    let before = crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed);
    assert!(!device.open(&settings));
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed),
        before + 1
    );
    assert!(device.open(&settings));
    assert!(device.quiesce());
    assert!(lease.lock().unwrap().owners.is_none());
    device.close();
    assert!(device.open(&settings));
    device.close();
}

#[test]
fn pending_radio_retirement_is_pumped_without_reopening_or_discarding_owners() {
    thread_local! { static PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    unsafe extern "C" fn quiesce(_: *mut c_void, _: *mut c_void) -> i32 {
        i32::from(PENDING.get())
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut table = service_table();
    table.radio_quiesce = Some(quiesce);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let mut host = Host::fixture_start(
        configuration("usb", &[]),
        media(),
        services,
        Instant::now(),
        clock(),
    )
    .unwrap();
    let lease = Arc::clone(&host.leases[0].1);
    let mut device = Device {
        name: LOCAL.into(),
        lease: Arc::clone(&lease),
        services,
    };
    PENDING.set(true);
    device.close();
    assert!(lease.lock().unwrap().quiescing);
    assert!(lease.lock().unwrap().worker.is_some());
    host.pump(clock()).unwrap();
    assert!(lease.lock().unwrap().quiescing);
    PENDING.set(false);
    host.pump(clock()).unwrap();
    assert!(lease.lock().unwrap().worker.is_none());
    assert!(lease.lock().unwrap().owners.is_some());
    device.close();
    assert!(host.fixture_stop(20));
}

#[cfg(target_os = "linux")]
#[test]
fn retired_station_preview_cannot_restore_over_the_reopened_port() {
    use crate::host::preview::Progress;
    use std::sync::atomic::Ordering;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let first = Mutex::new(native_maintenance::Calls::default());
    let second = Mutex::new(native_maintenance::Calls::default());
    let open = |calls| {
        Host::fixture_start(
            configuration("usb", &[]),
            media(),
            native_maintenance::tracked_services(calls),
            Instant::now(),
            clock(),
        )
        .unwrap()
    };
    let port = LOCAL.parse().unwrap();
    let apply = |host: &mut Host, gain| {
        let revision = host.radio_preparation.revision.clone().unwrap();
        let generation = host.handoff_owner(LOCAL).unwrap();
        let config = configuration(
            "usb",
            &[(Kind::RxAudio, "", json!({"output_gain_db": gain}))],
        );
        let staged = host.stage_radio_plans(config.runtime()).unwrap();
        assert!(host.modular_revision_matches(&revision));
        assert!(matches!(
            host.begin_radio_preview(port, revision.clone(), generation, Some(config.runtime())),
            Err(RuntimeError::Busy)
        ));
        drop(staged);
        let ticket = host
            .begin_radio_preview(port, revision, generation, Some(config.runtime()))
            .unwrap()
            .unwrap();
        assert_eq!(
            host.poll_radio_preview(&ticket, false),
            Ok(Progress::Complete)
        );
        ticket
    };
    let mut retiring = open(&first);
    let old_ticket = apply(&mut retiring, -6);
    assert!(retiring.fixture_stop(20));
    assert!(matches!(
        retiring.next_preview_recovery(),
        Err(RuntimeError::Restore)
    ));

    let mut reopened = open(&second);
    assert!(reopened.next_preview_recovery().unwrap().is_none());
    let _current_ticket = apply(&mut reopened, -3);
    let opens = crate::fixture::RADIO_OPENS.load(Ordering::Acquire);
    assert_eq!(
        reopened.poll_radio_preview(&old_ticket, true),
        Err(RuntimeError::Restore)
    );
    let (restore, reverse) = reopened.next_preview_recovery().unwrap().unwrap();
    assert!(
        !reverse,
        "the new owner's applied preview requires a fresh restore"
    );
    assert_eq!(
        reopened.poll_radio_preview(&restore, reverse),
        Ok(Progress::Complete)
    );
    assert!(reopened.next_preview_recovery().unwrap().is_none());
    assert_eq!(crate::fixture::RADIO_OPENS.load(Ordering::Acquire), opens);
    assert!(reopened.fixture_stop(21));
}

#[test]
fn retained_port_status_survives_shared_site_retirement_until_radio_quiesces() {
    thread_local! { static PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    unsafe extern "C" fn quiesce(_: *mut c_void, _: *mut c_void) -> i32 {
        i32::from(PENDING.get())
    }

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut table = service_table();
    table.radio_quiesce = Some(quiesce);
    // SAFETY: the isolated fixture callbacks and retained descriptor outlive the host.
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let config = |device: &str, add_port| {
        let mut ports = vec![(LOCAL, "1000", device, json!({}))];
        if add_port {
            ports.push((SECOND_LOCAL, "1001", "usb2", json!({})));
        }
        stations(
            &ports,
            &[
                (LOCAL, Kind::Allstarlink, "", json!({"enabled":false})),
                (
                    station::SITE,
                    Kind::Output,
                    "shared-relay",
                    json!({"enabled":false}),
                ),
                (LOCAL, Kind::Output, "port-relay", json!({"enabled":false})),
            ],
        )
    };
    let mut host = Host::fixture_start(
        config("usb", false),
        media(),
        services,
        Instant::now(),
        clock(),
    )
    .unwrap();
    assert!(
        host.status_text(station::SITE)
            .unwrap()
            .contains("site transmit-inhibited=")
    );
    assert!(
        host.status_text(LOCAL)
            .unwrap()
            .contains("site transmit-inhibited=")
    );

    #[cfg(target_os = "linux")]
    let check_resources = |host: &mut Host, site_present: bool| {
        use rpt_advanced_core::config::resources::{PortKey, candidate::ResourceScope};
        let site = ResourceScope::Site(station::SITE.parse().unwrap());
        let port = ResourceScope::Port(LOCAL.parse().unwrap());
        let config = host.runtime.modular_configuration().unwrap();
        let binding = |scope, key| {
            config
                .registry
                .named_binding(scope, Kind::Output, &PortKey::new(key))
                .unwrap()
                .id
        };
        let shared = binding(site, "shared-relay");
        let local = binding(port, "port-relay");
        let mut view = crate::management::live::Domain::default();
        host.live_site_status(&mut view, clock());
        assert_eq!(view.resources[&(port, local)]["key"], "port-relay");
        for scope in [site, port] {
            assert_eq!(view.resources.contains_key(&(scope, shared)), site_present);
        }
    };
    #[cfg(target_os = "linux")]
    check_resources(&mut host, true);

    #[cfg(target_os = "linux")]
    {
        // With no port in the selected configuration, render the retained
        // station snapshot without projecting additional site resources.
        let site_only = stations(&[], &[]);
        let port = rpt_advanced_core::config::resources::candidate::ResourceScope::Port(
            LOCAL.parse().unwrap(),
        );
        assert!(!site_only.runtime().scopes.contains_key(&port));
        let mut status = String::new();
        let retained = host.runtime.site_controller(LOCAL).unwrap().snapshot(0);
        host.write_site_status(site_only.runtime(), port, &mut status)
            .unwrap();
        let outputs: std::collections::BTreeSet<_> = status
            .lines()
            .filter_map(|line| line.trim().strip_prefix("output "))
            .map(|line| line.split_once(' ').unwrap().0)
            .collect();
        assert!(outputs.contains("port-relay"));
        assert_eq!(
            outputs,
            retained.outputs.keys().map(String::as_str).collect()
        );
    }

    #[cfg(target_os = "linux")]
    let incumbent = (
        LOCAL.parse().unwrap(),
        host.radio_preparation.revision.clone().unwrap(),
        host.handoff_owner(LOCAL).unwrap(),
    );

    struct ReleaseRadio;
    impl Drop for ReleaseRadio {
        fn drop(&mut self) {
            PENDING.set(false);
        }
    }
    let release_radio = ReleaseRadio;
    PENDING.set(true);
    let _attempt = host
        .fixture_begin_reload(config("replacement-usb", true), clock())
        .unwrap();
    assert!(host.runtime.reload_pending());
    #[cfg(target_os = "linux")]
    {
        assert!(!host.modular_revision_matches(&incumbent.1));
        assert!(matches!(
            host.begin_radio_preview(incumbent.0, incumbent.1, incumbent.2, None),
            Err(RuntimeError::Busy)
        ));
        let (_, lease) = host
            .leases
            .iter()
            .find(|(name, _)| name == SECOND_LOCAL)
            .expect("prepared new port reservation");
        {
            let reserved = lease.lock().unwrap();
            assert!(reserved.binding.next.is_some());
            assert!(reserved.binding.active.is_none());
        }
        assert_eq!(
            super::site::with_live_station(&host.leases, SECOND_LOCAL, |_, _| true),
            None,
            "unpublished port cannot supply site or status samples"
        );
    }
    // Match finish_reload_sites(false) when shutdown interrupts station handoff.
    drop(host.abort_sites());
    assert!(!host.stop(20));
    assert!(host.runtime.reload_pending());
    assert!(host.runtime.shared_site_name().is_none());
    assert_eq!(
        host.status_text(station::SITE),
        Err(RuntimeError::MissingNode)
    );
    let port_status = host.status_text(LOCAL).unwrap();
    assert!(
        port_status.contains("site transmit-inhibited="),
        "{port_status}"
    );
    assert!(
        port_status.contains(&format!("{LOCAL} has no active links")),
        "{port_status}"
    );

    #[cfg(target_os = "linux")]
    check_resources(&mut host, false);
    drop(release_radio);
    assert!(host.fixture_stop(21));
    assert_eq!(host.status_text(LOCAL), Err(RuntimeError::MissingNode));
}

#[test]
fn peer_radio_unkey_completes_remote_commands_with_the_original_reply_target() {
    use rpt_advanced_core::remote_base_command::RemoteCommand;
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = Host::fixture_start(
        remote::remote_configuration(),
        media(),
        remote::remote_services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    let (io, state) = peer(48000);
    host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock())
        .unwrap();
    pump_until(&mut host, |host| {
        named_peer_ready(host, "2000") && host.runtime.status(10)[0].1.retiring.is_none()
    });
    let reply = host.peers[0].control.reply_target();
    state.lock().unwrap().input.extend([
        Input::Text(b"!NEWKEY!"),
        Input::RadioKey,
        Input::Digit(b'*'),
        Input::Digit(b'6'),
        Input::Digit(b'5'),
        Input::Digit(b'1'),
        Input::RadioUnkey,
    ]);
    // Read the actual peer owner's events, separating the dispatch receipt from
    // submission so this test can verify which transport owns the answer.
    let deadline = Instant::now() + Duration::from_secs(3);
    let input = loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for peer unkey"
        );
        match host.peers[0].control.received_event() {
            Some(ReceivedEvent::Digit(symbol, receipt)) => {
                assert_eq!(receipt.reply, reply);
                assert!(
                    host.runtime
                        .node(LOCAL)
                        .unwrap()
                        .links()
                        .peer_digit("2000", symbol, receipt.at, receipt.reply)
                        .is_none()
                );
            }
            Some(ReceivedEvent::Unkey(receipt)) => {
                assert_eq!(receipt.reply, reply);
                let mut outcomes = host
                    .runtime
                    .node(LOCAL)
                    .unwrap()
                    .links()
                    .peer_remote_unkey(receipt.at, receipt.reply);
                assert_eq!(outcomes.len(), 1);
                let DigitOutcome::Mapped(input) = outcomes.pop().unwrap() else {
                    panic!("unkey must complete a mapped radio command")
                };
                break input;
            }
            Some(_) => {}
            None => std::thread::yield_now(),
        }
    };
    let LinkEffect::RemoteBase(operation) = host
        .runtime
        .dispatch_mapping(LOCAL, input, clock())
        .unwrap()
    else {
        panic!("radio operation")
    };
    assert_eq!(operation.remote, Some(RemoteCommand::Status { long: true }));
    assert_eq!(operation.reply.as_ref(), Some(&reply));
    assert_eq!(operation.origin.as_deref(), Some("2000"));
    assert!(host.fixture_stop(20));
}

#[test]
fn pending_audio_generation_bounds_adapter_refresh_retries() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    assert!(host.leases[0].1.lock().unwrap().quiesce());
    host.fixture_reload(
        configuration(
            "usb",
            &[(Kind::Allstarlink, "", json!({"callsign":"W1NEW"}))],
        ),
        clock(),
    )
    .unwrap();
    assert!(matches!(
        host.refresh(LOCAL, clock()),
        Err(RuntimeError::Busy)
    ));
    assert!(host.fixture_stop(20));
}

#[test]
fn saturated_media_publication_keeps_the_running_generation() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let active = host.runtime.status(10)[0].1.active;
    let mut held = Vec::new();
    // The worker retains two contexts plus two queued publications. The active
    // generation owns one slot; holding three candidates fills every other slot.
    for _ in 0..3 {
        loop {
            match prepared(
                LOCAL,
                host.runtime.settings(LOCAL).unwrap(),
                StationPeers {
                    links: &host.peers,
                    calls: Some(&host.phone_calls),
                    applications: &[],
                },
                media_worker(&mut host.media_workers, LOCAL).unwrap(),
                &mut host.text,
                host.services,
                StationAudio::Modular(host.radio_preparation.active_plan(LOCAL).unwrap()),
            ) {
                Ok(candidate) => {
                    held.push(candidate);
                    break;
                }
                // Let a queued candidate move into an unused context slot.
                Err(RuntimeError::Busy) => std::thread::yield_now(),
                Err(error) => panic!("unexpected preparation failure: {error:?}"),
            }
        }
    }
    assert!(matches!(
        host.refresh(LOCAL, clock()),
        Err(RuntimeError::Busy)
    ));
    assert_eq!(host.runtime.status(10)[0].1.active, active);
    assert!(matches!(
        host.fixture_reload(
            configuration(
                "usb",
                &[(
                    Kind::TxSignaling,
                    "",
                    json!({"ptt":{"timing":{"hang_ms":10}}})
                )]
            ),
            clock()
        ),
        Err(RuntimeError::Busy)
    ));
    assert_eq!(host.runtime.status(10)[0].1.active, active);
    drop(held);
    assert!(host.fixture_stop(20));
}

#[test]
fn queued_peer_events_after_runtime_stop_cannot_reenter_removed_node_policy() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let state = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });
    assert_eq!(host.site_shutdown(20), Ok(true));
    assert!(!host.runtime.stop(20));
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"K? * 3000 0 0"));
    for _ in 0..100 {
        if state.lock().unwrap().input.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(1));
    host.pump(clock()).unwrap();
    assert!(host.take_operations().is_empty());
    assert!(host.fixture_stop(30));
    assert_eq!(state.lock().unwrap().drops, 1);
}

#[test]
fn failed_audio_preparation_and_attachment_preserve_start_and_reload_state() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    RadioWorker::fail_next_for_test(crate::worker::TestFailure::Prepare);
    assert!(matches!(
        Host::fixture_start(
            configuration("usb", &[]),
            media(),
            services(),
            Instant::now(),
            clock()
        ),
        Err(RuntimeError::Device)
    ));
    let mut host = host();
    let old_document = Arc::clone(host.runtime.modular_configuration().unwrap());
    let revision = host.runtime.revision();
    let lease = Arc::clone(&host.leases[0].1);
    crate::fixture::RADIO_ACTIVATE_RESULT.store(1, std::sync::atomic::Ordering::Release);
    assert!(matches!(
        host.fixture_reload(
            stations(
                &[
                    (LOCAL, "1000", "usb", json!({})),
                    (SECOND_LOCAL, "2000", "usb2", json!({}))
                ],
                &[]
            ),
            clock()
        ),
        Err(RuntimeError::Device)
    ));
    assert!(Arc::ptr_eq(
        host.runtime.modular_configuration().unwrap(),
        &old_document
    ));
    assert_eq!(host.runtime.revision(), revision);
    assert_eq!(host.runtime.node_names(), [LOCAL]);
    assert!(Arc::ptr_eq(&host.leases[0].1, &lease));
    assert!(lease.lock().unwrap().worker.is_some());
    assert!(host.runtime.node(LOCAL).unwrap().register_audio().is_none());
    assert!(host.fixture_stop(20));
}

#[test]
#[cfg(target_os = "linux")]
fn speech_worker_start_failure_cannot_confirm_a_partial_radio_adoption() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let incumbent = host.radio_preparation.revision.clone().unwrap();
    let incumbent_runtime = host.runtime.revision();
    assert!(host.modular_revision_matches(&incumbent));

    // The physical station can accept a candidate while the secondary text
    // worker fails to start. Neither revision has a confirmed complete owner.
    TextExecutor::refuse_next_worker_start();
    let result = host.fixture_reload(
        configuration(
            "usb",
            &[(
                Kind::TxSignaling,
                "",
                json!({"ptt":{"timing":{"hang_ms":20}}}),
            )],
        ),
        clock(),
    );
    assert_eq!(result, Err(RuntimeError::Restore));
    assert_ne!(host.runtime.revision(), incumbent_runtime);
    assert_eq!(
        host.radio_preparation.revision.as_deref(),
        Some(incumbent.as_str())
    );
    assert!(!host.modular_revision_matches(&incumbent));
    assert_eq!(host.poll_reload(clock()), Err(RuntimeError::Preparation));
    assert!(host.fixture_stop(20));
}

#[test]
fn peer_processing_preparation_and_retirement_follow_the_audio_generation() {
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    struct State {
        reject: AtomicBool,
        next: AtomicUsize,
        prepared: Mutex<BTreeMap<usize, f64>>,
        destroyed: Mutex<BTreeSet<usize>>,
        processed: AtomicUsize,
    }
    // The SDK has no application context on its link descriptor. This fixture is
    // serialized by LIFECYCLE, and its state outlives every media callback.
    static TRACKER: std::sync::LazyLock<State> = std::sync::LazyLock::new(|| State {
        reject: AtomicBool::new(false),
        next: AtomicUsize::new(1),
        prepared: Default::default(),
        destroyed: Default::default(),
        processed: AtomicUsize::new(0),
    });
    unsafe extern "C" fn process(
        context: *mut c_void,
        _: u32,
        rate: u32,
        _: *mut i16,
        _: u32,
    ) -> i32 {
        if rate != 48000 {
            return -1;
        }
        TRACKER
            .processed
            .store(unsafe { *context.cast::<usize>() }, Ordering::Release);
        0
    }
    unsafe extern "C" fn destroy(context: *mut c_void) {
        let id = unsafe { Box::from_raw(context.cast::<usize>()) };
        assert!(
            TRACKER.destroyed.lock().unwrap().insert(*id),
            "each prepared processor retires once"
        );
    }
    unsafe extern "C" fn role(
        bytes: *const u8,
        len: u32,
        _: abi::UrpNativeProcessingDiagnostic,
        _: *mut c_void,
        out: *mut *mut abi::UrpPreparedLinkRole,
    ) -> i32 {
        let raw = unsafe { std::slice::from_raw_parts(bytes, len as usize) };
        let Ok(dto) = serde_json::from_slice::<Value>(raw) else {
            return -1;
        };
        let Some(threshold) = dto
            .pointer("/link/limiter/low/threshold_dbfs")
            .and_then(Value::as_f64)
        else {
            return -1;
        };
        unsafe { out.write(Box::into_raw(Box::new(threshold)).cast()) };
        0
    }
    unsafe extern "C" fn role_equal(
        a: *const abi::UrpPreparedLinkRole,
        b: *const abi::UrpPreparedLinkRole,
        out: *mut u32,
    ) -> i32 {
        unsafe { out.write(u32::from(*a.cast::<f64>() == *b.cast::<f64>())) };
        0
    }
    unsafe extern "C" fn role_destroy(role: *mut abi::UrpPreparedLinkRole) {
        if !role.is_null() {
            drop(unsafe { Box::from_raw(role.cast::<f64>()) });
        }
    }
    unsafe extern "C" fn prepare(
        role: *const abi::UrpPreparedLinkRole,
        ffmpeg: *const c_void,
        rate: u32,
        frames: u32,
        out: *mut *mut c_void,
    ) -> i32 {
        unsafe { out.write(ptr::null_mut()) };
        if TRACKER.reject.load(Ordering::Acquire)
            || ffmpeg.is_null()
            || rate != 48000
            || frames as usize != MAXIMUM_FRAMES
        {
            return -1;
        }
        let id = TRACKER.next.fetch_add(1, Ordering::Relaxed);
        let threshold = unsafe { *role.cast::<f64>() };
        assert!(
            TRACKER
                .prepared
                .lock()
                .unwrap()
                .insert(id, threshold)
                .is_none()
        );
        unsafe { out.write(Box::into_raw(Box::new(id)).cast()) };
        0
    }
    fn only_live(state: &State, expected_threshold: f64) -> usize {
        let prepared = state.prepared.lock().unwrap().clone();
        let destroyed = state.destroyed.lock().unwrap().clone();
        assert!(destroyed.iter().all(|id| prepared.contains_key(id)));
        let live: Vec<_> = prepared
            .iter()
            .filter(|(id, _)| !destroyed.contains(id))
            .collect();
        assert_eq!(
            live.len(),
            1,
            "discarded candidates retire; one adopted processor remains live"
        );
        let (&id, &threshold) = live[0];
        assert_eq!(threshold, expected_threshold);
        id
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let state = &*TRACKER;
    let api = unsafe {
        crate::configuration_radio::RadioPreparationApi::fixture_descriptors(|ordinary, roles| {
            ordinary.link_process = Some(process);
            ordinary.link_process_f32 = None;
            ordinary.link_destroy = Some(destroy);
            // The synthetic link handle cannot be passed to the provider's observer.
            ordinary.link_observer_create = None;
            roles.prepare = Some(role);
            roles.equal = Some(role_equal);
            roles.link_prepare = Some(prepare);
            roles.destroy = Some(role_destroy);
        })
    }
    .unwrap();
    let config = |threshold: i32| {
        configuration(
            "usb",
            &[(
                Kind::PeerAudio,
                "",
                json!({"multiband_limiter":{"low":{"threshold_dbfs":threshold}}}),
            )],
        )
    };
    let mut host = Host::management_only(
        media(),
        services(),
        Instant::now(),
        rpt_advanced_core::runtime::Runtime::idle(),
    )
    .unwrap();
    host.radio_preparation.fixture_set_api(api);
    host.fixture_reload(config(-10), clock()).unwrap();
    assert!(state.prepared.lock().unwrap().is_empty());
    #[cfg(target_os = "linux")]
    {
        use crate::{
            host::webrtc::PortAdmission, link::session::status::ReceiveStatus,
            management::live::WebRtcObservation,
        };

        let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
        let incumbent = host.runtime.status(10)[0].1.active;
        let observation = Arc::new(Mutex::new(WebRtcObservation {
            binding: "00000000-0000-4000-8000-000000000029".parse().unwrap(),
            connection_generation: 1,
            transceive: true,
            graph_generation: 0,
            anchor: None,
            codec_input: None,
            decoded: None,
            ingress: None,
            sender_rate: None,
            receiver_quality: Vec::new(),
        }));
        // With an empty station, the transceive application's ingress is the
        // only candidate that requests a link processing instance.
        state.reject.store(true, Ordering::Release);
        let refused = host.attach_webrtc(
            PortAdmission {
                port: LOCAL.parse().unwrap(),
                session: "00000000-0000-4000-8001-000000000029".parse().unwrap(),
                transceive: true,
                keys: Some(Arc::new(ReceiveStatus::unkeyed())),
                closed: Arc::default(),
                observation: Arc::clone(&observation),
            },
            owner,
            clock(),
        );
        state.reject.store(false, Ordering::Release);
        assert!(matches!(refused, Err(RuntimeError::Preparation)));
        assert_eq!(host.runtime.status(10)[0].1.active, incumbent);
        assert_eq!(observation.lock().unwrap().graph_generation, 0);
        pump_until(&mut host, |host| host.applications.is_empty());
        assert!(state.prepared.lock().unwrap().is_empty());
    }
    let codec_rate = 8_000;
    let _peer = attach_at_rate(
        &mut host,
        "2000",
        LinkAction::Transceive,
        Mode::TRANSCEIVE,
        codec_rate,
    );
    assert_eq!(
        host.peers[0].control.snapshot().unwrap().input_rate,
        codec_rate,
        "the ingress ring must retain the negotiated codec rate"
    );
    pump_until(&mut host, |host| {
        host.runtime.status(10)[0].1.retiring.is_none()
    });
    let original = only_live(state, -10.0);
    pump_until(&mut host, |_| {
        state.processed.load(Ordering::Acquire) == original
    });
    let incumbent_connection = host.peers[0].control.connection_generation();
    host.runtime.incoming(LOCAL, "2001", true).unwrap();
    let (candidate_io, candidate_peer) = peer(codec_rate);
    state.reject.store(true, Ordering::Release);
    let rejected = host.attach_peer(LOCAL, "2001", Mode::TRANSCEIVE, candidate_io, clock());
    state.reject.store(false, Ordering::Release);
    assert_eq!(rejected, Err(RuntimeError::Preparation));
    pump_until(&mut host, |host| {
        named_peer_ready(host, "2000") && candidate_peer.lock().unwrap().drops == 1
    });
    assert_eq!(host.peers.len(), 1);
    assert_eq!(
        host.peers[0].control.connection_generation(),
        incumbent_connection
    );
    assert_eq!(only_live(state, -10.0), original);

    let prior_document = Arc::clone(host.runtime.modular_configuration().unwrap());
    let prior_revision = host.runtime.revision();
    let prior_generation = host.runtime.status(10)[0].1.active;
    let prepared = state.prepared.lock().unwrap().clone();
    let destroyed = state.destroyed.lock().unwrap().clone();
    state.reject.store(true, Ordering::Relaxed);
    assert_eq!(
        host.fixture_reload(config(-11), clock()),
        Err(RuntimeError::Preparation)
    );
    assert!(Arc::ptr_eq(
        host.runtime.modular_configuration().unwrap(),
        &prior_document
    ));
    assert_eq!(host.runtime.revision(), prior_revision);
    assert_eq!(host.runtime.status(10)[0].1.active, prior_generation);
    let after_prepared = state.prepared.lock().unwrap().clone();
    let after_destroyed = state.destroyed.lock().unwrap().clone();
    assert_eq!(after_prepared, prepared);
    assert_eq!(after_destroyed, destroyed);
    assert_eq!(only_live(state, -10.0), original);
    state.processed.store(0, Ordering::Release);
    pump_until(&mut host, |_| {
        state.processed.load(Ordering::Acquire) == original
    });
    state.reject.store(false, Ordering::Relaxed);
    let mut accepted = None;
    pump_until(&mut host, |host| {
        match host.fixture_reload(config(-11), clock()) {
            Err(RuntimeError::Busy) => {
                // Discarded candidates may still occupy dispatcher publication credit.
                // Busy never changes the adopted configuration or processor.
                assert!(Arc::ptr_eq(
                    host.runtime.modular_configuration().unwrap(),
                    &prior_document
                ));
                assert_eq!(host.runtime.revision(), prior_revision);
                assert_eq!(host.runtime.status(10)[0].1.active, prior_generation);
                assert_eq!(only_live(state, -10.0), original);
                false
            }
            result => {
                accepted = Some(result);
                true
            }
        }
    });
    accepted
        .expect("bounded control pump observed a non-Busy result")
        .unwrap();
    pump_until(&mut host, |host| {
        host.runtime.status(10)[0].1.retiring.is_none()
    });
    let replacement = only_live(state, -11.0);
    assert_ne!(replacement, original);
    pump_until(&mut host, |_| {
        state.processed.load(Ordering::Acquire) == replacement
    });
    assert!(state.destroyed.lock().unwrap().contains(&original));
    assert!(host.fixture_stop(20));
    let prepared: BTreeSet<_> = state.prepared.lock().unwrap().keys().copied().collect();
    let destroyed = state.destroyed.lock().unwrap().clone();
    assert_eq!(
        prepared, destroyed,
        "every successful preparation, including discarded candidates, retires at shutdown"
    );
}

#[test]
fn failed_device_restoration_leaves_inactive_generations_safe_to_pump_and_stop() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    static FAIL: AtomicBool = AtomicBool::new(false);
    static OPEN_ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
    static DESTROYS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn open(
        context: *mut c_void,
        plan: *const c_void,
        maximum: usize,
        output: *mut *mut c_void,
    ) -> i32 {
        OPEN_ATTEMPTS.fetch_add(1, Ordering::AcqRel);
        if FAIL.load(Ordering::Acquire) {
            unsafe {
                output.write(std::ptr::null_mut());
            }
            -1
        } else {
            unsafe {
                crate::fixture::station::BINDING.0.open_prepared.unwrap()(
                    context, plan, maximum, output,
                )
            }
        }
    }
    unsafe extern "C" fn destroy(context: *mut c_void, handle: *mut c_void) {
        DESTROYS.fetch_add(1, Ordering::AcqRel);
        unsafe { (*crate::fixture::host_descriptor()).radio_destroy.unwrap()(context, handle) };
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    FAIL.store(false, Ordering::Release);
    OPEN_ATTEMPTS.store(0, Ordering::Release);
    DESTROYS.store(0, Ordering::Release);
    let mut table = service_table();
    table.context = ptr::without_provenance_mut(1);
    let mut binding = crate::fixture::station::BINDING.0;
    binding.open_prepared = Some(open);
    table.station_binding = Box::leak(Box::new(binding));
    table.radio_destroy = Some(destroy);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let mut host = Host::fixture_start(
        configuration("usb", &[]),
        media(),
        services,
        Instant::now(),
        clock(),
    )
    .unwrap();
    let state = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });
    // Retain the real TX guard through the busy rejection and the subsequent pending handoff.
    let lease = host.leases[0].1.clone();
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    let held = owners.1.acquire().unwrap();
    // Quiescing gave us exclusive callback storage. Reopen the incumbent plan
    // so the typed provider can classify the next change on its actual handle.
    let mut incumbent = Device {
        name: LOCAL.into(),
        lease: lease.clone(),
        services: host.services,
    };
    incumbent.close();
    assert!(incumbent.restore(held.settings()));
    let active = host.runtime.status(10)[0].1.active;
    assert_eq!(active, Some(held.id()));
    assert_eq!(host.runtime.status(10)[0].1.protected_owners, 1);
    let previous = Arc::clone(host.runtime.modular_configuration().unwrap());
    let revision = host.runtime.revision();
    let resources = || {
        (
            OPEN_ATTEMPTS.load(Ordering::Acquire),
            DESTROYS.load(Ordering::Acquire),
        )
    };
    let before = resources();
    assert_eq!(before, (2, 1));
    let work = host.runtime.node(LOCAL).unwrap().work().unwrap();
    FAIL.store(true, Ordering::Release);
    // Exercise the physical rejection itself before applying any account edits.
    let first = configuration("unavailable", &[]);
    let ticket = host.stage_radio_plans(first.runtime()).unwrap();
    host.prepare_core(&ticket, first.runtime().clone(), clock())
        .unwrap();
    assert_eq!(
        host.begin_core_adoption(
            ticket,
            "work-held".into(),
            Default::default(),
            first.inputs().clone(),
            clock()
        ),
        Err(RuntimeError::Busy)
    );
    assert!(host.modular_rollback_confirmed("work-held"));
    assert!(lease.lock().unwrap().binding.next.is_none());
    assert_eq!(host.runtime.status(10)[0].1.active, active);
    assert!(Arc::ptr_eq(
        host.runtime.modular_configuration().unwrap(),
        &previous
    ));
    assert_eq!(host.runtime.revision(), revision);
    assert!(!host.runtime.reload_pending());
    assert_eq!(resources(), before);
    assert!(work.is_current());

    // Core can acknowledge its rollback without matching the last Host confirmation.
    let ticket = host.stage_radio_plans(first.runtime()).unwrap();
    host.prepare_core(&ticket, first.runtime().clone(), clock())
        .unwrap();
    let confirmed_revision = host.activated_revision;
    host.activated_revision = revision.checked_add(1).unwrap();
    let result = host.begin_core_adoption(
        ticket,
        "wrong-confirmed-revision".into(),
        Default::default(),
        first.inputs().clone(),
        clock(),
    );
    host.activated_revision = confirmed_revision;
    assert_eq!(result, Err(RuntimeError::Busy));
    assert!(host.runtime.reload_rollback_confirmed());
    assert!(!host.modular_rollback_confirmed("wrong-confirmed-revision"));
    assert_eq!(resources(), before);
    assert!(work.is_current());
    drop(work);

    let mut adoption = host
        .fixture_begin_reload(configuration("unavailable", &[]), clock())
        .unwrap();
    assert!(host.runtime.reload_pending());
    assert!(host.radio_preparation.adopting.is_some());
    assert!(matches!(
        host.stage_radio_plans(first.runtime()),
        Err(RuntimeError::Busy)
    ));
    assert_eq!(adoption.poll(&mut host, clock()), Ok(false));
    assert_eq!(host.runtime.status(10)[0].1.active, active);
    assert_eq!(host.runtime.status(10)[0].1.protected_owners, 1);
    assert!(host.runtime.node(LOCAL).unwrap().work().is_none());
    assert!(Arc::ptr_eq(
        host.runtime.modular_configuration().unwrap(),
        &previous
    ));
    assert_eq!(host.runtime.revision(), revision);
    // The incumbent physical callbacks have quiesced, while the outstanding
    // software guard still prevents the candidate or reverse open.
    assert_eq!(resources(), (before.0, before.1 + 1));

    drop(held);
    lease.lock().unwrap().owners = Some(owners);
    assert_eq!(host.runtime.status(10)[0].1.protected_owners, 0);
    // The regular pump can finish a failed restore before the adoption owner polls.
    host.pump(clock()).unwrap();
    assert!(!host.runtime.reload_pending());
    assert_eq!(host.poll_reload(clock()), Err(RuntimeError::Restore));
    assert_eq!(
        adoption.poll(&mut host, clock()),
        Err(RuntimeError::Restore)
    );
    assert!(Arc::ptr_eq(
        host.runtime.modular_configuration().unwrap(),
        &previous
    ));
    assert_eq!(host.runtime.revision(), revision);
    assert!(!host.runtime.reload_pending());
    assert!(host.radio_preparation.rollback.is_none());
    assert!(lease.lock().unwrap().binding.next.is_none());
    assert_eq!(resources(), (before.0 + 2, before.1 + 1));
    assert!(host.runtime.status(10)[0].1.active.is_none());
    assert!(!host.status_text(LOCAL).unwrap().contains("local-rx:"));
    // A late peer acknowledgment cannot reactivate a failed radio generation.
    let (inbound, _input) = InboundRing::open(48000, InboundPolicy::Peer).unwrap();
    let (_, outbound) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    host.peers[0]
        .control
        .send(PeerCommand::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: true,
            outbound,
        })
        .ok()
        .unwrap();
    std::thread::sleep(Duration::from_millis(2));
    pump_until(&mut host, |host| {
        !host.peers[0].control.snapshot().unwrap().ended
    });
    pump_until(&mut host, |host| {
        host.runtime.status(10)[0].1.retiring.is_none()
    });
    // Failed restore retains the configured node after reclaiming its audio generation.
    assert!(host.runtime.status(10)[0].1.active.is_none());
    host.pump(clock()).unwrap();
    assert!(host.fixture_stop(20));
    assert_eq!(state.lock().unwrap().drops, 1);
    assert_eq!(resources(), (before.0 + 2, before.1 + 1));
}

#[test]
fn stopped_host_status_does_not_retain_a_retired_radio_lease() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = host();
    assert!(host.fixture_stop(20));
    host.prune_leases();
    assert!(host.leases.is_empty());
    assert_eq!(host.status_text(LOCAL), Err(RuntimeError::MissingNode));
}

#[test]
fn peer_ending_before_refresh_is_reaped_without_a_connected_announcement() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = host();
    let (io, state) = peer_with_async(48000, true);
    {
        // This case requires an ended session before the first station refresh.
        let mut provider = state.lock().unwrap();
        provider.fail_ready = true;
        provider.finish_first_step_before_registration = true;
    }
    assert_eq!(
        host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock()),
        Ok(())
    );
    assert!(host.peers.is_empty());
    pump_until(&mut host, |_| state.lock().unwrap().drops == 1);
    assert_eq!(state.lock().unwrap().drops, 1);
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    assert!(!render_queued_telemetry(&mut host, &mut owners));
    lease.lock().unwrap().owners = Some(owners);
    assert!(host.status_text(LOCAL).unwrap().contains("no active links"));
    assert!(host.fixture_stop(20));
}

#[test]
fn replacement_retry_classification_preserves_non_busy_failures() {
    assert!(matches!(replacement_completed(Ok(1)), Ok(true)));
    assert!(matches!(
        replacement_completed(Err(RuntimeError::Busy)),
        Ok(false)
    ));
    for error in [
        RuntimeError::Preparation,
        RuntimeError::MissingNode,
        RuntimeError::Device,
    ] {
        assert_eq!(replacement_completed(Err(error.clone())), Err(error));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn unconfigured_host_rejects_native_echo_peers_without_starting_media() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = Host::management_only(
        media(),
        services(),
        Instant::now(),
        rpt_advanced_core::runtime::Runtime::idle(),
    )
    .unwrap();
    assert!(host.runtime.modular_configuration().is_none());
    for incoming in [true, false] {
        let (io, provider) = crate::link::session::tests::source_peer_on(LOCAL);
        let result = if incoming {
            host.incoming_peer(io, "192.0.2.2", clock())
        } else {
            host.attach_peer(LOCAL, "3002000", Mode::TRANSCEIVE, io, clock())
        };
        assert_eq!(result, Err(RuntimeError::MissingNode));
        let state = provider.lock().unwrap();
        assert_eq!(state.drops, 1);
        assert!(state.bound_radio.is_none());
        assert!(state.texts.is_empty());
    }
    assert!(matches!(
        host.command(LOCAL, operation(LinkAction::Command, "invalid"), clock()),
        Err(RuntimeError::MissingNode)
    ));
    assert!(host.peers.is_empty());
    assert!(host.fixture_stop(20));
}

#[test]
fn peer_without_a_live_local_radio_is_rejected_before_starting_media() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (local, expected) in [
        ("missing", RuntimeError::MissingNode),
        (LOCAL, RuntimeError::Device),
    ] {
        let mut host = host();
        assert!(host.leases[0].1.lock().unwrap().quiesce());
        let (io, state) = peer(48000);
        assert_eq!(
            host.attach_peer(local, "2000", Mode::TRANSCEIVE, io, clock()),
            Err(expected)
        );
        assert!(host.peers.is_empty());
        let state = state.lock().unwrap();
        assert!(
            state.texts.is_empty(),
            "link setup must not start before radio binding"
        );
        assert_eq!(state.drops, 1);
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn rejected_radio_binding_drops_peer_without_starting_media_or_admitting_it() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = host();
    let (io, state) = peer(8000);
    {
        let mut state = state.lock().unwrap();
        state.fail_bind = true;
        state.input.push_back(Input::Audio(vec![0.25; 160]));
    }
    assert_eq!(
        host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock()),
        Err(RuntimeError::Preparation)
    );
    assert!(host.peers.is_empty());
    {
        let state = state.lock().unwrap();
        assert!(state.texts.is_empty() && state.audio.is_empty());
        assert_eq!(state.input.len(), 1, "no frame may be read before binding");
        assert_eq!(state.drops, 1);
    }
    assert!(host.fixture_stop(20));
}

#[test]
fn stopped_peer_io_owner_rejects_and_releases_a_prepared_session() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    host.peer_io.stop();
    let (io, state) = peer(48000);
    assert_eq!(
        host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock()),
        Err(RuntimeError::Rejected)
    );
    assert!(host.peers.is_empty());
    assert_eq!(state.lock().unwrap().drops, 1);
    assert!(host.fixture_stop(20));
}

#[test]
fn incoming_and_outgoing_peers_bind_to_their_nodes_existing_radio_leases() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = Host::fixture_start(
        stations(
            &[
                (LOCAL, "1000", "west-radio", json!({})),
                (SECOND_LOCAL, "2000", "east-radio", json!({})),
            ],
            &[],
        ),
        media(),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let opens = crate::fixture::RADIO_OPENS.load(std::sync::atomic::Ordering::Relaxed);
    for (local, remote, incoming) in [(LOCAL, "3000", true), (SECOND_LOCAL, "4000", false)] {
        if incoming {
            host.runtime.incoming(local, remote, true).unwrap();
        } else {
            let LinkEffect::Connect(attempt) = host
                .runtime
                .command(
                    local,
                    operation(LinkAction::Transceive, remote),
                    clock(),
                    false,
                )
                .unwrap()
            else {
                panic!("expected outbound dial");
            };
            assert!(
                host.runtime
                    .finish_connect(local, attempt, true, clock())
                    .unwrap()
            );
        }
        let (io, state) = peer(8000);
        host.attach_peer(local, remote, Mode::TRANSCEIVE, io, clock())
            .unwrap();
        assert_eq!(state.lock().unwrap().bound_radio.as_deref(), Some(local));
    }
    assert_eq!(
        crate::fixture::RADIO_OPENS.load(std::sync::atomic::Ordering::Relaxed),
        opens,
        "binding must reuse existing radio reservations"
    );
    assert!(host.fixture_stop(20));
}

#[test]
fn live_vad_policy_updates_ring_reserve_without_reopening_the_radio() {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::fixture::RADIO_VAD_MODE.store(0, std::sync::atomic::Ordering::Release);
        }
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _restore = Restore;
    crate::fixture::RADIO_VAD_MODE.store(1, std::sync::atomic::Ordering::Release);
    let mut host = host();
    assert!(
        host.status_text(LOCAL).unwrap().contains("reserve=160ms"),
        "initial policy must reserve onset before callbacks activate"
    );
    let opens = crate::fixture::RADIO_OPENS.load(std::sync::atomic::Ordering::Relaxed);
    let drops = crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed);
    let generation = host.runtime.status(10)[0].1.active;
    for (mode, expected) in [
        (0, "reserve=0ms"),
        (1, "reserve=160ms"),
        (2, "reserve=160ms"),
        (0, "reserve=0ms"),
    ] {
        crate::fixture::RADIO_VAD_MODE.store(mode, std::sync::atomic::Ordering::Release);
        pump_until(&mut host, |host| {
            host.status_text(LOCAL).unwrap().contains(expected)
        });
        assert_eq!(host.runtime.status(10)[0].1.active, generation);
        assert_eq!(
            crate::fixture::RADIO_OPENS.load(std::sync::atomic::Ordering::Relaxed),
            opens
        );
        assert_eq!(
            crate::fixture::RADIO_DROPS.load(std::sync::atomic::Ordering::Relaxed),
            drops
        );
    }
    assert!(host.fixture_stop(20));
}

#[test]
fn replayed_peer_digits_require_current_receipt_provenance() {
    use rpt_advanced_core::link::PeerSignals;

    let signals = PeerSignals::new();
    let origin = signals.reply_target().regeneration_origin().unwrap();
    let digit = || LinkEffect::Digit(DigitOutcome::ReceivedDigit('5', origin.clone()));

    assert!(matches!(
        received_effect(digit(), Some(origin.clone())),
        LinkEffect::Digit(DigitOutcome::ReceivedDigit('5', retained)) if retained == origin
    ));
    assert!(matches!(received_effect(digit(), None), LinkEffect::None));
    signals.end();
    assert!(matches!(
        received_effect(digit(), Some(origin.clone())),
        LinkEffect::None
    ));
}

// Install an actual registered command owner on the native host used by the media race.
pub(crate) fn with_ingress_mute(
    run: impl FnOnce(
        &rpt_advanced_core::link::PeerSignals,
        &mut Host,
        rpt_advanced_core::config::resources::candidate::ResourceId,
        RuntimeClock,
        [DigitOutcome; 2],
    ),
) {
    use rpt_advanced_core::link::{PeerIdentity, PeerSignals};
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = host();
    let port = LOCAL.parse().unwrap();
    let signals = PeerSignals::new();
    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .attach_ingress(
            PeerIdentity::from_operator("2000").unwrap(),
            signals.reply_target(),
        )
        .unwrap();
    // Capture the actual receipt-time regeneration tokens; publication after a mute must recheck them.
    let received = ['5', '5'].map(|symbol| {
        DigitOutcome::ReceivedDigit(
            symbol,
            signals.reply_target().regeneration_origin().unwrap(),
        )
    });
    run(&signals, &mut host, port, clock(), received);
    host.runtime.peer_detached(LOCAL, "2000", clock().now_ms);
    assert!(host.fixture_stop(20));
}

#[cfg(target_os = "linux")]
#[test]
fn playback_status_reports_media_failure_and_recovers_after_a_delayed_drain() {
    use crate::management::status::edges::Payload;
    use rpt_advanced_core::audio::{PcmRead, PcmStreamReader};

    struct Recording {
        fails: bool,
    }
    impl PcmStreamReader for Recording {
        fn render(&mut self, output: &mut [f32]) -> PcmRead {
            if self.fails {
                return PcmRead::Failed;
            }
            let Some(sample) = output.first_mut() else {
                return PcmRead::Pending;
            };
            *sample = 0.25;
            PcmRead::FinalSamples(1)
        }
    }

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let station = host.handoff_owner(LOCAL).unwrap();
    let port = LOCAL.parse().unwrap();
    let lease = Arc::clone(&host.leases[0].1);
    assert!(lease.lock().unwrap().quiesce());
    let mut owners = lease.lock().unwrap().owners.take().unwrap();
    let _ = host.status_edges.drain();

    let mut now_ms = clock().now_ms;
    let mut render = |host: &mut Host, fails| {
        host.runtime
            .queue_rf_voice(
                LOCAL,
                Box::new(Recording { fails }),
                Some("Recorded notice"),
            )
            .unwrap();
        let mut pcm = [0.0; 12_480];
        owners
            .1
            .acquire()
            .unwrap()
            .state()
            .controller
            .process_audio(false, false, &[], &mut pcm);
        now_ms += 260;
        (now_ms, pcm.iter().any(|sample| *sample != 0.0))
    };
    let collect = |host: &mut Host, now_ms| {
        host.collect_telemetry_status(LOCAL, now_ms);
        let (lost, edges) = host.status_edges.drain();
        let playback: Vec<_> = edges
            .into_iter()
            .filter_map(|edge| {
                let Payload::Telemetry {
                    id,
                    playback_generation,
                    kind,
                    value,
                    terminal,
                } = edge.payload
                else {
                    return None;
                };
                assert_eq!(
                    (edge.port, edge.generation, playback_generation),
                    (port, station, station)
                );
                Some((id, kind, value, terminal))
            })
            .collect();
        (lost, playback)
    };

    let (now, audible) = render(&mut host, true);
    assert!(!audible);
    let (lost, failed) = collect(&mut host, now);
    assert!(!lost);
    let [
        (queued, "telemetry.queued", Some(waiting), None),
        (retired, "telemetry.failed", None, Some(fault)),
    ] = failed.as_slice()
    else {
        panic!("expected one admitted playback followed by a terminal media fault: {failed:?}");
    };
    assert_eq!(queued, retired);
    assert_eq!(waiting["phase"], "queued");
    assert_eq!(fault["phase"], "failed");
    assert_eq!(fault["quality"], "fault");
    assert_eq!(fault["reason"], "media_source");
    assert!(fault.get("display_text").is_none());

    // Finish normal clips faster than the observer drains its bounded callback trace.
    let mut last = now;
    for _ in 0..64 {
        let (at, audible) = render(&mut host, false);
        assert!(audible);
        last = at;
    }
    let (lost, backlog) = collect(&mut host, last);
    assert!(
        lost,
        "lost callback observations must request stream resynchronization"
    );
    assert!(!backlog.is_empty());

    let (now, audible) = render(&mut host, false);
    assert!(audible);
    let (lost, fresh) = collect(&mut host, now);
    assert!(!lost);
    let [
        (admitted, "telemetry.queued", Some(_), None),
        (started, "telemetry.started", Some(playing), None),
        (finished, "telemetry.finished", None, Some(complete)),
    ] = fresh.as_slice()
    else {
        panic!("expected a new complete playback lifecycle after resynchronization: {fresh:?}");
    };
    assert_ne!(admitted, queued);
    assert_eq!(admitted, started);
    assert_eq!(admitted, finished);
    assert_eq!(playing["display_text"], "Recorded notice");
    assert_eq!(complete["quality"], "valid");
    lease.lock().unwrap().owners = Some(owners);
    assert!(host.fixture_stop(now));
}

#[cfg(target_os = "linux")]
#[test]
fn radio_status_overflow_reaches_stream_without_misattributing_edges() {
    use crate::management::status::edges::{Payload, RadioEdge, RadioSignal};
    use crate::worker::RadioStatus;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let owner = host.handoff_owner(LOCAL).unwrap();
    let port = LOCAL.parse().unwrap();
    let radio = RadioStatus::default();
    let _ = host.status_edges.drain();

    for at_ms in 0..=64 {
        radio.edges.push(RadioEdge {
            at_ms,
            signal: RadioSignal::Transmit {
                requested: Some(at_ms % 2 == 0),
                ctcss_requested: None,
            },
        });
    }
    host.collect_radio_status(LOCAL, Some(owner), &radio);
    let (lost, ready) = host.status_edges.drain();
    assert!(lost, "a dropped callback edge requires snapshot recovery");
    assert_eq!(ready.len(), 64);
    for (index, edge) in ready.into_iter().enumerate() {
        assert_eq!(
            (edge.port, edge.generation, edge.at_ms),
            (port, owner, index as u64)
        );
        assert!(matches!(
            edge.payload,
            Payload::Radio(RadioSignal::Transmit { requested: Some(value), .. })
                if value == (index % 2 == 0)
        ));
    }

    for (local, generation) in [(LOCAL, None), ("unregistered", Some(owner))] {
        radio.edges.push(RadioEdge {
            at_ms: 65,
            signal: RadioSignal::Fault,
        });
        host.collect_radio_status(local, generation, &radio);
        assert!(radio.edges.pop().is_none());
    }
    let (lost, ready) = host.status_edges.drain();
    assert!(!lost && ready.is_empty());
    assert!(host.fixture_stop(20));
}

#[cfg(target_os = "linux")]
#[test]
fn host_reloads_static_speech_and_retires_its_inflight_provider_on_shutdown() {
    use crate::media::{
        prewarm::Prewarm,
        text::tests::{SpeechFixture, preparer},
    };
    use std::time::Duration;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let profile = |text| {
        configuration(
            "usb",
            &[
                (
                    Kind::TelemetrySettings,
                    "",
                    json!({"speech":{"voice":"voice.onnx","level_db":0}}),
                ),
                (
                    Kind::Identifier,
                    "warm",
                    json!({
                        "first_key_only": true,
                        "speech":{"text":text,"model":"voice.onnx"},
                        "morse":{"text":"ID"}
                    }),
                ),
            ],
        )
    };
    let first = "Await first station cue.";
    let second = "Await replacement station cue.";
    let provider = Arc::new(SpeechFixture::default());
    let mut host = Host::fixture_start(
        profile(first),
        preparer(Arc::clone(&provider)),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let baseline_owners = Arc::strong_count(&provider);
    let (worker, jobs) = Prewarm::recording(host.media.clone());
    let receive = |expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let offer = jobs
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("selected static speech request");
            assert!(offer.request.prewarm && !offer.request.literal);
            assert_eq!(offer.request.valid_from, None);
            if offer.request.text.as_str() == expected {
                break offer;
            }
            offer.done.send(()).unwrap();
        }
    };
    let publish = |host: &mut Host, expected: &str| {
        use crate::media::speech_control::ConfirmedSet;
        let accepted = Arc::clone(host.runtime.modular_configuration().unwrap());
        assert!(
            accepted
                .speech_prewarm()
                .iter()
                .any(|clip| clip.text == expected)
        );
        let set = ConfirmedSet::capture(
            host.runtime
                .confirm_station_replacements_with_media(&accepted)
                .unwrap(),
            Arc::clone(&accepted),
        )
        .unwrap();
        set.bindings().unwrap();
        host.media.speech_selection.publish(Some(Arc::clone(&set)));
        host.prewarm_speech(accepted);
        host.media
            .speech_selection
            .acknowledge_for_test(Some(Arc::clone(&set)));
        set
    };

    let revision = host.radio_preparation.revision.clone().unwrap();
    Prewarm::fail_next_start_for_test();
    publish(&mut host, first);
    assert!(host.speech_prewarm.is_none());
    assert!(host.modular_revision_matches(&revision));
    assert_eq!(Arc::strong_count(&provider), baseline_owners);

    host.speech_prewarm = Some(worker);
    let selection = publish(&mut host, first);
    let initial = receive(first);
    assert_eq!(initial.scope.port, LOCAL.parse::<uuid::Uuid>().unwrap());
    assert!(selection.bindings().unwrap().iter().any(|binding| {
        binding.model == initial.model && binding.selector.as_os_str() == "voice.onnx"
    }));

    // The same Arc and voice cannot keep an outstanding attempt alive after withdrawal.
    host.media.speech_selection.acknowledge_for_test(None);
    host.media
        .speech_selection
        .acknowledge_for_test(Some(selection));
    let resumed = receive(first);
    assert!(initial.done.is_closed());
    assert_eq!(initial.model, resumed.model);

    let foreground = host.media.activity.begin();
    host.fixture_reload(profile(second), clock()).unwrap();
    publish(&mut host, second);
    drop(foreground);
    let replacement = receive(second);
    assert!(resumed.done.is_closed());
    assert_ne!(initial.scope.catalog, replacement.scope.catalog);
    assert_eq!(initial.scope.port, replacement.scope.port);
    assert!(provider.opened.lock().unwrap().is_empty());

    assert!(host.fixture_stop(20));
    assert!(replacement.done.is_closed());
    assert!(host.speech_prewarm.is_none());
    assert_eq!(Arc::strong_count(&provider), baseline_owners);
}

#[cfg(target_os = "linux")]
#[test]
fn clock_speech_forecast_uses_distinct_notice_windows_when_local_time_is_available() {
    unsafe extern "C" fn local_time(
        _: *mut c_void,
        seconds: i64,
        output: *mut abi::rptadv_local_time_v1,
    ) -> i32 {
        let minute = match seconds {
            60 => 1,
            120 => 2,
            _ => return -1,
        };
        // The host supplies a writable local-time result for this synchronous callback.
        let Some(output) = (unsafe { output.as_mut() }) else {
            return -1;
        };
        output.valid = 1;
        output.year = 1970;
        output.month = 1;
        output.day = 1;
        output.weekday = 4;
        output.hour = 0;
        output.minute = minute;
        output.second = 0;
        0
    }

    let mut table = service_table();
    table.local_time = Some(local_time);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let start = RuntimeClock {
        wall_seconds: 100,
        ..clock()
    };
    let mut host = Host::fixture_start(
        configuration(
            "usb",
            &[
                (
                    Kind::Message,
                    "station-clock",
                    json!({"speech":{"text":"Station clock { $time }."},"morse":{"text":"TIME"}}),
                ),
                (
                    Kind::Macro,
                    "connect",
                    json!({"actions":[{"action":"connect","parameter":"2000"}]}),
                ),
                (
                    Kind::Macro,
                    "countdown",
                    json!({"actions":[{"action":"message","message":"{ scheduled-link-change }","destination":"local"}]}),
                ),
                (
                    Kind::Event,
                    "daily-link",
                    json!({"start":{"at":"every day at 0:04 in UTC","macro":"connect","warnings":[{"at":"every day at 0:02 in UTC","macro":"countdown"}]}}),
                ),
            ],
        ),
        media(),
        services,
        Instant::now(),
        start,
    )
    .unwrap();

    let requests = host.forecast_speech_requests(start, 60);
    let clock_speech: Vec<_> = requests
        .iter()
        .filter(|(_, source, _)| source.text.starts_with("Station clock "))
        .collect();
    let [next, current] = clock_speech.as_slice() else {
        panic!("one local clock message per minute");
    };
    assert_eq!(next.2, (120, 180));
    assert_eq!(current.2, (60, 120));
    assert_ne!(next.1.text, current.1.text);
    assert_eq!(next.0.port(), LOCAL.parse().unwrap());
    assert!(next.0.admits_new_work());

    let (_, countdown, validity) = requests
        .iter()
        .find(|(_, source, _)| source.text.contains("Connecting"))
        .expect("scheduled link warning");
    assert!(countdown.text.contains("2 minutes"));
    assert_eq!(*validity, (120, 121));

    let later = RuntimeClock {
        wall_seconds: 120,
        ..start
    };
    let with_unavailable_next = host.forecast_speech_requests(later, 120);
    let valid_current: Vec<_> = requests
        .into_iter()
        .filter(|(_, _, (from, _))| *from == 120)
        .collect();
    let project = |(owner, source, validity): crate::media::prewarm::TimedSpeech| {
        (owner.port(), owner.generation(), source, validity)
    };
    let held = valid_current[0].0.clone();
    assert!(
        with_unavailable_next
            .into_iter()
            .map(project)
            .eq(valid_current.into_iter().map(project))
    );
    assert!(host.fixture_stop(20));
    assert!(!held.admits_new_work());
}

#[cfg(target_os = "linux")]
#[test]
fn status_keeps_a_calendar_issue_separate_from_an_independent_startup_event() {
    use rpt_advanced_core::{
        config::resources::{PortKey, candidate::ResourceScope},
        schedule::{CivilTime, Weekday},
    };
    use std::collections::BTreeMap;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let configuration = configuration(
        "usb",
        &[
            (
                Kind::Macro,
                "report",
                json!({"actions": [{"action": "link_status"}]}),
            ),
            (
                Kind::Event,
                "bounded-calendar",
                json!({"start": {
                    "at": "every month on the 31st at 09:00 except 9998-05-01 during feb",
                    "macro": "report"
                }}),
            ),
            (
                Kind::Event,
                "startup",
                json!({"start": {"at": "controller_start", "macro": "report"}}),
            ),
        ],
    );
    let port = LOCAL.parse().unwrap();
    let scope = ResourceScope::Port(port);
    let resource_id = |name| {
        configuration
            .runtime()
            .registry
            .named_binding(scope, Kind::Event, &PortKey::new(name))
            .unwrap()
            .id
    };
    let recurrence = resource_id("bounded-calendar");
    let startup = resource_id("startup");
    let clock = RuntimeClock {
        wall_seconds: 1_770_638_400,
        civil: Some((
            CivilTime::new(2026, 2, 9, Weekday::Monday, 12, 0).unwrap(),
            0,
        )),
        ..clock()
    };
    let mut host =
        Host::fixture_start(configuration, media(), services(), Instant::now(), clock).unwrap();
    let owners = BTreeMap::from([(port, host.handoff_owner(LOCAL).unwrap())]);
    let before = host.live_domain(&owners, clock).unwrap();
    assert_eq!(
        before.resources[&(scope, recurrence)],
        json!({"issue": "limit"})
    );
    assert_eq!(before.resources[&(scope, startup)], json!({"issue": null}));

    let (effect, receipt) = host
        .runtime
        .advance_commands(LOCAL, clock)
        .unwrap()
        .unwrap();
    host.immediate(LOCAL, effect, clock).unwrap();
    receipt.settle(true);
    assert!(
        host.runtime
            .advance_commands(LOCAL, clock)
            .unwrap()
            .is_none()
    );
    let after = host.live_domain(&owners, clock).unwrap();
    assert_eq!(
        after.resources[&(scope, recurrence)],
        before.resources[&(scope, recurrence)]
    );
    assert_eq!(
        after.resources[&(scope, startup)],
        json!({
            "issue": null,
            "last_start": {
                "nominal_wall_seconds": clock.wall_seconds,
                "observed_wall_seconds": clock.wall_seconds,
                "outcome": "completed"
            }
        })
    );
    assert!(host.fixture_stop(20));
}

#[cfg(target_os = "linux")]
#[test]
fn replacing_an_unacknowledged_peer_publishes_only_the_successor_lifecycle() {
    assert_successor_lifecycle(false);
}

#[cfg(target_os = "linux")]
#[test]
fn a_station_redirect_after_logical_departure_cannot_publish_the_old_peer() {
    assert_successor_lifecycle(true);
}

#[cfg(target_os = "linux")]
fn assert_successor_lifecycle(pump_before_physical_detach: bool) {
    use crate::management::status::edges::Payload;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let blocker = attach(&mut host, "4000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let reserve_receiver_dial = |host: &mut Host| {
        let effect = host
            .runtime
            .command(
                LOCAL,
                operation(LinkAction::Transceive, "2000"),
                clock(),
                false,
            )
            .unwrap();
        let LinkEffect::Connect(attempt) = effect else {
            panic!("expected a receiver dial reservation");
        };
        assert_eq!(
            host.runtime.finish_connect(LOCAL, attempt, true, clock()),
            Ok(true)
        );
        PendingLinkDial {
            outgoing: true,
            receiver: host.runtime.node(LOCAL).unwrap().command_work(),
            operator_wait: host.runtime.begin_operator_work(LOCAL),
            ..PendingLinkDial::default()
        }
    };

    let mut first_dial = reserve_receiver_dial(&mut host);
    assert!(first_dial.receiver.is_some());
    let pause = Arc::new(Barrier::new(2));
    blocker.lock().unwrap().pause = Some(Arc::clone(&pause));

    // Both polling peers share one native I/O owner. Hold its existing readiness
    // callback until the first 2000 endpoint is queued but cannot acknowledge ingress.
    pause.wait();
    let first = host.attach_peer_observed(
        LOCAL,
        "2000",
        Mode::TRANSCEIVE,
        peer(48000).0,
        clock(),
        &mut first_dial,
    );
    pause.wait();
    first.unwrap();
    let predecessor = host
        .peers
        .iter()
        .find(|peer| peer.remote == "2000")
        .unwrap();
    assert!(!predecessor.control.status_connected);
    let previous = predecessor.control.connection_generation();
    assert!(host.pending_link_dials.contains_key(&previous));

    // Logical departure and its physical detach are separate executor operations.
    let effect = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::Disconnect, "2000"),
            clock(),
            false,
        )
        .unwrap();
    assert!(matches!(effect, LinkEffect::Detach(_)));
    if pump_before_physical_detach {
        // Engine::operation and Engine::effect are separate control submissions.
        // Service the native redirect from the ticker between those submissions.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match host.pump(clock()) {
                Ok(()) => {
                    assert!(Instant::now() < deadline, "missing predecessor redirect");
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => {
                    assert_eq!(
                        error,
                        RuntimeError::Link(rpt_advanced_core::link::AdmissionError::Denied)
                    );
                    break;
                }
            }
        }
        host.immediate(LOCAL, effect, clock()).unwrap();
        assert!(host.peers.iter().all(|peer| peer.remote != "2000"));
    }
    let mut successor_dial = reserve_receiver_dial(&mut host);
    assert!(successor_dial.receiver.is_some());
    host.attach_peer_observed(
        LOCAL,
        "2000",
        Mode::TRANSCEIVE,
        peer(48000).0,
        clock(),
        &mut successor_dial,
    )
    .unwrap();
    pump_until(&mut host, |host| {
        host.peers
            .iter()
            .any(|peer| peer.remote == "2000" && !peer.superseded && peer.control.status_connected)
    });
    let successor = host
        .peers
        .iter()
        .find(|peer| peer.remote == "2000" && !peer.superseded)
        .unwrap()
        .control
        .connection_generation();
    assert_ne!(previous, successor);
    assert!(host.pending_link_dials.is_empty());
    host.detach(LOCAL, "2000", clock().now_ms);
    let (lost, events) = host.status_edges.drain();
    assert!(!lost);
    let events: Vec<_> = events
        .into_iter()
        .filter_map(|edge| match edge.payload {
            Payload::Peer {
                id,
                connection,
                kind,
                ..
            } if id == "allstarlink:2000" => Some((connection, kind)),
            _ => None,
        })
        .collect();
    assert_eq!(
        events,
        [
            (successor, "link.connected"),
            (successor, "link.disconnected")
        ]
    );
    assert!(host.fixture_stop(20));
}

#[cfg(target_os = "linux")]
#[test]
fn status_keeps_network_connect_and_disconnect_between_captures() {
    use crate::management::status::edges::Payload;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, peer(8000).0, clock())
        .unwrap();
    pump_until(&mut host, |host| {
        host.peers
            .first()
            .is_some_and(|peer| peer.control.status_connected)
    });
    assert!(host.peers[0].announced);
    let connection = host.peers[0].control.connection_generation();
    host.peer_status_connected(LOCAL, connection, clock().now_ms);
    host.detach(LOCAL, "2000", clock().now_ms);
    assert!(host.peers.is_empty());
    // The same late ingress receipt carries both the status and announcement.
    host.peer_status_connected(LOCAL, connection, clock().now_ms);
    host.announce_peer_attachment(LOCAL, "2000", connection);
    let (lost, edges) = host.status_edges.drain();
    assert!(!lost);
    let observed: Vec<_> = edges
        .into_iter()
        .filter_map(|edge| match edge.payload {
            Payload::Peer {
                id,
                connection: generation,
                kind,
                value,
            } => {
                assert_eq!(id, "allstarlink:2000");
                assert_eq!(generation, connection);
                Some((kind, value))
            }
            _ => None,
        })
        .collect();
    let [(connected, Some(status)), (disconnected, None)] = observed.as_slice() else {
        panic!("expected one exact connect and disconnect");
    };
    assert_eq!(*connected, "link.connected");
    assert_eq!(*disconnected, "link.disconnected");
    assert_eq!(status["state"], "connected");
    assert_eq!(status["direction"], "incoming");
    assert_eq!(status["muted"], false);
    assert_eq!(status["connection_generation"], connection.to_string());
    assert!(host.fixture_stop(20));
}

#[cfg(target_os = "linux")]
#[test]
fn a_connect_status_acknowledgement_cannot_publish_after_the_port_stops() {
    use crate::management::status::edges::Payload;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    let (io, provider) = peer(8000);
    host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock())
        .unwrap();
    let control = &host.peers[0].control;
    assert!(!control.status_connected);
    let connection = control.connection_generation();
    let _ = host.status_edges.drain();

    // Stop the runtime before the host handles a delayed provider ingress receipt.
    assert_eq!(host.site_shutdown(20), Ok(true));
    let _ = host.runtime.stop(20);
    assert!(host.runtime.node(LOCAL).is_none());
    host.peer_status_connected(LOCAL, connection, 21);
    assert!(host.peers[0].control.status_connected);
    let (lost, edges) = host.status_edges.drain();
    assert!(!lost);
    assert!(
        edges
            .iter()
            .all(|edge| !matches!(edge.payload, Payload::Peer { .. }))
    );
    assert!(host.fixture_stop(22));
    assert_eq!(provider.lock().unwrap().drops, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn polled_link_status_uses_the_successor_while_the_previous_owner_retires() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let provider = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    pump_until(&mut host, |host| host.peers[0].control.status_connected);
    let mut predecessor = host.peers.remove(0);
    let previous = predecessor.control.connection_generation();

    let effect = host
        .runtime
        .command(
            LOCAL,
            operation(LinkAction::Disconnect, "2000"),
            clock(),
            false,
        )
        .unwrap();
    assert!(matches!(effect, LinkEffect::Detach(_)));
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .retire_source(&predecessor.control.reply_target());
    predecessor.superseded = true;
    predecessor.control.stop();

    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, peer(8000).0, clock())
        .unwrap();
    pump_until(&mut host, |host| host.peers[0].control.status_connected);
    let current = host.peers[0].control.connection_generation();
    assert_ne!(current, previous);

    // Hold the old owner record at the observation boundary after logical
    // replacement. Normally the next control turn removes this record.
    host.peers.insert(0, predecessor);
    let port = LOCAL.parse().unwrap();
    let owners = [(port, host.handoff_owner(LOCAL).unwrap())].into();
    let domain = host.live_domain(&owners, clock()).unwrap();
    let [link] = domain.ports[&port].peers.as_slice() else {
        panic!("expected one live link for the replacement");
    };
    assert_eq!(link.node.as_deref(), Some("2000"));
    assert_eq!(link.connection, Some(current));
    assert_eq!(link.state, "connected");

    drop(host.peers.remove(0));
    assert!(host.fixture_stop(20));
    assert_eq!(provider.lock().unwrap().drops, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn status_recovers_latest_peer_key_after_a_bounded_edge_backlog() {
    use crate::management::status::edges::Payload;
    use std::collections::BTreeMap;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let port = LOCAL.parse().unwrap();
    let owner = host.handoff_owner(LOCAL).unwrap();
    let (io, provider) = peer(8000);
    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock())
        .unwrap();
    pump_until(&mut host, |host| host.peers[0].control.status_connected);
    let connection = host.peers[0].control.connection_generation();
    let _ = host.status_edges.drain();

    let await_provider = || {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if provider.lock().unwrap().input.is_empty() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "peer did not consume its observations"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let drain_peer_status = |host: &mut Host| {
        host.collect_peer_status_edges();
        let (lost, edges) = host.status_edges.drain();
        let keys: Vec<_> = edges
            .into_iter()
            .filter_map(|edge| {
                let Payload::Peer {
                    id,
                    connection: actual,
                    kind,
                    value,
                } = edge.payload
                else {
                    return None;
                };
                assert_eq!(
                    (edge.port, edge.generation, actual),
                    (port, owner, connection)
                );
                assert_eq!(id, "allstarlink:2000");
                let keyed = match kind {
                    "link.keyed" => true,
                    "link.unkeyed" => false,
                    _ => panic!("unexpected peer status edge {kind}"),
                };
                assert_eq!(value.unwrap()["transmit_keyed"], keyed);
                Some(keyed)
            })
            .collect();
        (lost, keys)
    };
    {
        let mut provider = provider.lock().unwrap();
        provider.input.push_back(Input::Text(b"!NEWKEY!"));
        provider.input.extend((0..=64).map(|index| {
            if index % 2 == 0 {
                Input::RadioKey
            } else {
                Input::RadioUnkey
            }
        }));
        // Reading the duplicate confirms the independent media owner handled the final edge.
        provider.input.push_back(Input::RadioKey);
    }
    await_provider();

    let (lost, keys) = drain_peer_status(&mut host);
    assert!(
        lost,
        "capture requests a fresh snapshot when an edge was dropped"
    );
    assert_eq!(
        keys,
        (0..64).map(|index| index % 2 == 0).collect::<Vec<_>>()
    );
    let owners = BTreeMap::from([(port, owner)]);
    let domain = host.live_domain(&owners, clock()).unwrap();
    let [peer] = domain.ports[&port].peers.as_slice() else {
        panic!("expected the same live link after resynchronization");
    };
    let current = (peer.connection, peer.state, peer.transmit_keyed);
    assert_eq!(current, (Some(connection), "connected", Some(true)));

    provider
        .lock()
        .unwrap()
        .input
        .extend([Input::RadioUnkey, Input::RadioUnkey]);
    await_provider();
    assert_eq!(drain_peer_status(&mut host), (false, vec![false]));

    // Let the provider queue one more key before publishing the port removal.
    provider
        .lock()
        .unwrap()
        .input
        .extend([Input::RadioKey, Input::RadioKey]);
    await_provider();
    assert_eq!(host.peers[0].control.receive_status_key(), Some(true));

    let disabled = stations(&[(LOCAL, "1000", "usb", json!({"enabled":false}))], &[]);
    host.fixture_reload(disabled, clock()).unwrap();
    assert!(host.peers.is_empty());
    assert!(matches!(
        host.live_domain(&owners, clock()),
        Err(RuntimeError::MissingNode)
    ));
    let (lost, edges) = host.status_edges.drain();
    assert!(!lost);
    assert!(
        edges
            .iter()
            .all(|edge| !matches!(edge.payload, Payload::Peer { .. })),
        "peer status was published for a retired port"
    );
    assert!(host.fixture_stop(20));
}

#[cfg(target_os = "linux")]
#[test]
fn status_samples_each_webrtc_station_independently_while_one_route_is_publishing() {
    use crate::{
        host::webrtc::PortAdmission, link::session::status::ReceiveStatus,
        management::live::WebRtcObservation,
    };
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = Host::fixture_start(
        stations(
            &[
                (LOCAL, "1000", "usb", json!({})),
                (SECOND_LOCAL, "1001", "usb2", json!({})),
            ],
            &[],
        ),
        media(),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let mut owners = std::collections::BTreeMap::new();
    let mut endpoints = Vec::new();
    let mut views = Vec::new();
    let prepare = |port, connection: u64, transceive: bool, closed| {
        let binding = format!("00000000-0000-4000-8000-{connection:012}")
            .parse()
            .unwrap();
        let session = format!("00000000-0000-4000-8001-{connection:012}")
            .parse()
            .unwrap();
        let view = Arc::new(Mutex::new(WebRtcObservation {
            binding,
            connection_generation: connection,
            transceive,
            graph_generation: 0,
            anchor: None,
            codec_input: None,
            decoded: None,
            ingress: None,
            sender_rate: None,
            receiver_quality: Vec::new(),
        }));
        PortAdmission {
            port,
            session,
            transceive,
            keys: transceive.then(|| Arc::new(ReceiveStatus::unkeyed())),
            closed,
            observation: view,
        }
    };
    let port = LOCAL.parse().unwrap();
    let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
    let settled = |host: &mut Host| {
        host.applications.is_empty()
            && host
                .runtime
                .status(clock().now_ms)
                .iter()
                .all(|(_, status)| status.retiring.is_none())
    };

    // Browser cancellation before the media task takes the queued endpoint.
    let request = prepare(port, 5, false, Arc::default());
    let cancelled = request.observation.clone();
    let routes = host.attach_webrtc(request, owner.clone(), clock()).unwrap();
    assert_eq!(cancelled.lock().unwrap().graph_generation, 0);
    drop(routes);
    pump_until(&mut host, settled);
    assert_eq!(cancelled.lock().unwrap().graph_generation, 0);

    // The same binding may already have an admitted source. A losing receipt
    // must not publish its graph or retire the current source.
    let request = prepare(port, 6, false, Arc::default());
    let rejected = request.observation.clone();
    let binding = rejected.lock().unwrap().binding;
    let incumbent = rpt_advanced_core::link::PeerSignals::for_webrtc(binding.uuid()).reply_target();
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .attach_ingress(PeerIdentity::webrtc(binding.uuid()), incumbent.clone())
        .unwrap();
    let mut routes = host.attach_webrtc(request, owner, clock()).unwrap();
    let mut endpoint = None;
    pump_until(&mut host, |_| {
        endpoint = routes.take();
        endpoint.is_some()
    });
    let endpoint = endpoint.unwrap();
    assert!(!endpoint.admitted());
    assert_eq!(
        host.pump(clock()),
        Err(RuntimeError::Link(
            rpt_advanced_core::link::AdmissionError::Stale
        ))
    );
    assert!(!routes.live());
    assert!(!endpoint.admitted());
    assert!(!incumbent.ended());
    assert_eq!(rejected.lock().unwrap().graph_generation, 0);
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .retire_source(&incumbent);
    drop(endpoint);
    drop(routes);
    pump_until(&mut host, settled);

    for (local, connection, transceive) in [(LOCAL, 7_u64, true), (SECOND_LOCAL, 8, false)] {
        let port = local.parse().unwrap();
        let admission = |closed| prepare(port, connection, transceive, closed);
        let request = admission(Arc::default());
        let view = request.observation.clone();
        let binding = view.lock().unwrap().binding;
        let owner = host.runtime.node(local).unwrap().command_work().unwrap();
        owners.insert(port, owner.id());
        let other = if local == LOCAL { SECOND_LOCAL } else { LOCAL };
        let other_owner = host.runtime.node(other).unwrap().command_work().unwrap();
        assert!(other_owner.is_current());
        assert!(matches!(
            host.attach_webrtc(admission(Arc::default()), other_owner, clock()),
            Err(RuntimeError::Rejected)
        ));
        let already_closed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        assert!(matches!(
            host.attach_webrtc(admission(already_closed), owner.clone(), clock()),
            Err(RuntimeError::Rejected)
        ));
        let mut routes = host.attach_webrtc(request, owner.clone(), clock()).unwrap();
        let application = host.applications.last().unwrap();
        assert!(application.status_observation().is_none());
        if transceive {
            // A published transport stamp cannot supply an ingress observer before attachment.
            view.lock().unwrap().graph_generation = 1;
            let observation = application.status_observation().unwrap();
            assert!(observation.ingress.is_none());
            assert_eq!(observation.connection_generation, connection);
            view.lock().unwrap().graph_generation = 0;
        }
        assert!(matches!(
            host.attach_webrtc(admission(Arc::default()), owner, clock()),
            Err(RuntimeError::Rejected)
        ));
        let mut endpoint = None;
        pump_until(&mut host, |_| {
            if endpoint.is_none() {
                endpoint = routes.take();
            }
            endpoint.as_ref().is_some_and(|e| e.admitted())
        });
        endpoints.push((routes, endpoint.unwrap()));
        views.push((port, binding, connection, transceive, view));
    }
    for busy in [false, true, false] {
        let _publishing = busy.then(|| views[0].4.lock().unwrap());
        let sample = host.live_domain(&owners, clock()).unwrap();
        for (i, (port, binding, connection, transceive, _)) in views.iter().enumerate() {
            let status = &sample.ports[port];
            if busy && i == 0 {
                assert!(status.peers.is_empty());
                assert!(status.webrtc.is_empty());
                continue;
            }
            assert_eq!(
                status.webrtc.keys().copied().collect::<Vec<_>>(),
                [*binding]
            );
            assert_eq!(status.webrtc[binding].connection_generation, *connection);
            let [peer] = status.peers.as_slice() else {
                panic!("expected only this station's admitted route")
            };
            assert_eq!(peer.media_binding, Some(binding.to_string()));
            assert_eq!(peer.connection, Some(*connection));
            assert_eq!(
                peer.mode,
                Some(if *transceive { "transceive" } else { "listen" })
            );
            assert_eq!(peer.transmit_keyed, transceive.then_some(false));
        }
    }
    let (routes, endpoint) = endpoints.remove(0);
    drop(endpoint);
    let closing = host
        .applications
        .iter()
        .find(|app| app.binding == views[0].1)
        .unwrap();
    assert!(closing.status_observation().unwrap().ingress.is_none());
    drop(routes);
    assert!(closing.status_observation().is_none());
    pump_until(&mut host, |host| host.applications.len() == 1);
    assert_eq!(host.applications[0].binding, views[1].1);
    let sample = host.live_domain(&owners, clock()).unwrap();
    let retired = &sample.ports[&views[0].0];
    assert!(retired.peers.is_empty());
    assert!(retired.webrtc.is_empty());
    let remaining = &sample.ports[&views[1].0];
    assert_eq!(remaining.peers.len(), 1);
    assert_eq!(
        remaining.webrtc[&views[1].1].connection_generation,
        views[1].2
    );
    // Another browser has selected the same station but has not yet attached.
    let port = views[1].0;
    let previous = host
        .runtime
        .node(SECOND_LOCAL)
        .unwrap()
        .command_work()
        .unwrap();
    let waiting = prepare(port, 9, false, Arc::default());
    pump_until(&mut host, |host| {
        host.runtime
            .status(10)
            .iter()
            .all(|(_, status)| status.retiring.is_none())
    });
    host.fixture_reload(stations(&[(LOCAL, "1000", "usb", json!({}))], &[]), clock())
        .unwrap();
    assert!(!previous.is_current());
    assert!(host.runtime.node(SECOND_LOCAL).is_none());
    assert!(matches!(
        host.attach_webrtc(
            prepare(port, 10, false, Arc::default()),
            previous.clone(),
            clock(),
        ),
        Err(RuntimeError::MissingNode)
    ));
    pump_until(&mut host, |host| {
        host.applications.is_empty()
            && host
                .runtime
                .status(10)
                .iter()
                .all(|(_, status)| status.retiring.is_none())
    });
    assert!(!endpoints[0].0.live());
    assert!(!endpoints[0].1.admitted());

    host.fixture_reload(
        stations(
            &[
                (LOCAL, "1000", "usb", json!({})),
                (SECOND_LOCAL, "1001", "usb2", json!({})),
            ],
            &[],
        ),
        clock(),
    )
    .unwrap();
    let current = host
        .runtime
        .node(SECOND_LOCAL)
        .unwrap()
        .command_work()
        .unwrap();
    assert!(!Arc::ptr_eq(&previous, &current));
    assert!(matches!(
        host.attach_webrtc(waiting, previous, clock()),
        Err(RuntimeError::Rejected)
    ));
    let sample = host
        .live_domain(&[(port, current.id())].into(), clock())
        .unwrap();
    assert!(sample.ports[&port].peers.is_empty());
    assert!(sample.ports[&port].webrtc.is_empty());

    drop(endpoints);
    assert!(host.fixture_stop(170));
}

#[test]
fn webrtc_status_retains_busy_observations_and_reports_overflow_on_the_live_route() {
    use crate::{
        host::webrtc::PortAdmission,
        link::session::status::ReceiveStatus,
        management::{live::WebRtcObservation, status::edges::Payload},
    };

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let port = LOCAL.parse().unwrap();
    let binding = "00000000-0000-4000-8000-000000000003".parse().unwrap();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let observation = Arc::new(Mutex::new(WebRtcObservation {
        binding,
        connection_generation: 7,
        transceive: true,
        graph_generation: 0,
        anchor: None,
        codec_input: None,
        decoded: None,
        ingress: None,
        sender_rate: None,
        receiver_quality: Vec::new(),
    }));
    let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
    let generation = owner.id();
    let mut routes = host
        .attach_webrtc(
            PortAdmission {
                port,
                session: "00000000-0000-4000-8000-000000000004".parse().unwrap(),
                transceive: true,
                keys: Some(keys.clone()),
                closed: Arc::default(),
                observation: observation.clone(),
            },
            owner,
            clock(),
        )
        .unwrap();
    // A receive edge can be pending while the station is still waiting for
    // the media endpoint to acknowledge installation.
    let _ = host.status_edges.drain();
    keys.observe(90, true);
    keys.observe(91, false);
    host.collect_peer_status_edges();
    assert!(host.status_edges.drain().1.is_empty());
    assert!(keys.pending());

    let mut endpoint = None;
    pump_until(&mut host, |_| {
        if endpoint.is_none() {
            endpoint = routes.take();
        }
        endpoint.as_ref().is_some_and(|route| route.admitted())
    });
    host.collect_peer_status_edges();
    assert!(!keys.pending());
    let (lost, edges) = host.status_edges.drain();
    assert!(!lost);
    let observed = edges
        .iter()
        .filter_map(|edge| match &edge.payload {
            Payload::Peer { kind, .. } if matches!(*kind, "link.keyed" | "link.unkeyed") => {
                Some((edge.at_ms, *kind))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(observed, [(90, "link.keyed"), (91, "link.unkeyed")]);
    let text = host.status_text(LOCAL).unwrap();
    assert!(text.lines().any(|line| line.starts_with("  webrtc ")));

    // A delayed control poll misses one toggle while the media owner is publishing its snapshot.
    let publishing = observation.lock().unwrap();
    for tick in 0..65 {
        keys.observe(100 + tick, tick % 2 == 0);
    }
    host.collect_peer_status_edges();
    let (lost, edges) = host.status_edges.drain();
    assert!(lost && edges.is_empty());
    assert!(keys.pending());
    drop(publishing);

    host.collect_peer_status_edges();
    let (lost, edges) = host.status_edges.drain();
    assert!(!lost);
    assert_eq!(edges.len(), 64);
    for (i, edge) in edges.into_iter().enumerate() {
        assert_eq!(
            (edge.port, edge.generation, edge.at_ms),
            (port, generation, 100 + i as u64)
        );
        let Payload::Peer {
            id,
            connection,
            kind,
            ..
        } = edge.payload
        else {
            panic!("expected a WebRTC receive transition");
        };
        assert_eq!(id, format!("webrtc:{binding}"));
        assert_eq!(connection, 7);
        assert_eq!(
            kind,
            if i % 2 == 0 {
                "link.keyed"
            } else {
                "link.unkeyed"
            }
        );
    }
    let domain = host
        .live_domain(&[(port, generation)].into(), clock())
        .unwrap();
    let peer = domain.ports[&port]
        .peers
        .iter()
        .find(|peer| peer.kind == "webrtc")
        .unwrap();
    assert_eq!(peer.transmit_keyed, Some(true));

    // The media endpoint may retire before the next control poll sees its last unkey.
    keys.observe(165, false);
    drop(endpoint);
    host.collect_peer_status_edges();
    assert!(host.status_edges.drain().1.is_empty());
    assert!(keys.pending());
    drop(routes);
    assert!(host.fixture_stop(170));
}

#[cfg(target_os = "linux")]
#[path = "host_ordinary_file_route_tests.rs"]
mod ordinary_file_route_red;

#[cfg(target_os = "linux")]
#[path = "host_ordinary_actual_worker_tests.rs"]
mod ordinary_actual_worker_tests;

#[cfg(target_os = "linux")]
#[path = "host_confirmed_voice_tests.rs"]
mod confirmed_voice_tests;

#[cfg(target_os = "linux")]
pub(crate) fn prewarm_station(profile: PreparedConfiguration) -> Host {
    Host::fixture_start(profile, media(), services(), Instant::now(), clock()).unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn host_stop_waits_for_the_real_speech_control_owner_to_finish() {
    use crate::media::speech_control::Publisher;
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = host();
    let (entered, resume) = Publisher::pause_next_start_for_test();
    host.speech_selection = Some(
        host.media
            .speech_selection
            .start(Duration::from_millis(100))
            .unwrap(),
    );
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match host.poll_stop(20) {
            Err("speech control has not stopped") => break,
            Err(other) => {
                assert!(
                    Instant::now() < deadline,
                    "earlier shutdown barrier: {other}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(()) => panic!("host released the still-running speech control owner"),
        }
    }
    assert!(
        host.speech_selection
            .as_ref()
            .is_some_and(|owner| !owner.finished())
    );
    resume.send(()).unwrap();
    assert!(host.fixture_stop(20));
    assert!(host.speech_selection.is_none());
}

#[test]
fn native_gap86_host_pumps_retiring_only_radio_generation() {
    thread_local! { static PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    unsafe extern "C" fn quiesce(_: *mut c_void, _: *mut c_void) -> i32 {
        i32::from(PENDING.get())
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut table = service_table();
    table.radio_quiesce = Some(quiesce);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let mut host = Host::fixture_start(
        configuration("usb", &[]),
        media(),
        services,
        Instant::now(),
        clock(),
    )
    .unwrap();
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            PENDING.set(false);
        }
    }
    let release = Release;
    PENDING.set(true);
    // Stop the real runtime while the physical device's actual fixture
    // quiescence receipt remains pending. Only a retiring owner is visible.
    assert_eq!(host.site_shutdown(10), Ok(true));
    assert!(!host.runtime.stop(10));
    let statuses = host.runtime.status(10);
    assert!(statuses.iter().any(|(name, status)| name == LOCAL
        && status.active.is_none()
        && status.retiring.is_some()));
    let now = RuntimeClock {
        now_ms: 11,
        ..clock()
    };
    host.pump(now).unwrap();
    assert!(host.leases.iter().any(|(name, _)| name == LOCAL));
    drop(release);
    assert!(host.fixture_stop(20));
    eprintln!("ACTUAL_RETIRING_ONLY_RADIO_GENERATION_PUMPED");
}

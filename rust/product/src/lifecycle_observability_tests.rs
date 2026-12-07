use super::Engine;
use crate::{
    fixture::{self, station::LOCAL},
    lifecycle::{SKIP_TICKER_THREAD, tests as lifecycle},
};
use rpt_advanced_core::{
    command::{Command, LinkAction},
    config::resources::candidate::{ResourceKind as Kind, ResourceScope as Scope},
    management::routes::Target,
    runtime::{RuntimeClock, dtmf::DigitOperation},
    schedule::{CivilTime, Weekday},
};
use serde_json::{Value, json};
use std::{
    ptr,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

fn at(hour: u8, minute: u8, second: u8) -> RuntimeClock {
    let seconds = u64::from(hour) * 3600 + u64::from(minute) * 60 + u64::from(second);
    RuntimeClock {
        now_ms: seconds * 1000,
        wall_seconds: 1_795_586_400 + seconds as i64,
        wall_subsecond_ms: 0,
        civil: Some((
            CivilTime::new(2026, 11, 25, Weekday::Wednesday, hour, minute).unwrap(),
            second,
        )),
    }
}

fn settle(engine: &Arc<Engine>, clock: RuntimeClock) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !lifecycle::fixture_jobs_finished(engine) {
        assert!(Instant::now() < deadline, "fixture dial did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
    engine.pump(clock, false).unwrap();
    engine.refresh_domain(None, true);
}

#[test]
fn cached_calendar_handoff_reports_boundary_disconnect_and_dial_outcomes() {
    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(lifecycle::fixture_stop(), 0);
    fixture::PEER_DIAL_RESULT.store(0, Ordering::Release);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let local = LOCAL.parse().unwrap();
    let scope = Scope::Port(local);
    let configuration = fixture::station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (
                LOCAL,
                Kind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                LOCAL,
                Kind::Allstarlink,
                "",
                json!({
                    "node_number":1000, "iax":{"registration_url":""},
                    "static_nodes":{"2000":{"host":"127.0.0.1","port":4569,"source":"127.0.0.1"}}
                }),
            ),
            (
                LOCAL,
                Kind::Macro,
                "connect",
                json!({"actions":[{"action":"connect","parameter":"2000"}]}),
            ),
            (
                LOCAL,
                Kind::Macro,
                "disconnect",
                json!({"actions":[{"action":"disconnect","parameter":"2000"}]}),
            ),
            (
                LOCAL,
                Kind::Macro,
                "warning",
                json!({"actions":[{"action":"rx_mute_toggle","target":"port"}]}),
            ),
            (
                LOCAL,
                Kind::Event,
                "coffee",
                json!({
                    "start":{"at":"every weekday at 09:30 in America/Chicago","macro":"connect"},
                    "end":{"at":"every weekday at 09:32 in America/Chicago","macro":"disconnect",
                           "warnings":[{"at":"every weekday at 09:31 in America/Chicago","macro":"warning"}]}
                }),
            ),
        ],
    );
    let event = configuration.runtime().scopes[&scope].events.events[0]
        .binding
        .id;
    // SAFETY: these linked fixture table entries and the leaked table live through Product stop.
    let mut table = unsafe { fixture::host_descriptor().read() };
    table.asl_provider = ptr::from_ref(&fixture::asl::PROVIDER);
    let engine = unsafe {
        lifecycle::fixture_engine_with_site(
            configuration,
            Box::leak(Box::new(table)),
            fixture::control_descriptor(),
            None,
            Some(at(9, 29, 59)),
        )
    }
    .unwrap();
    let observe = || {
        let observed = engine.modular_observed();
        assert!(observed.owners.contains_key(&local));
        let peer_attached = observed.domain.ports[&local]
            .peers
            .iter()
            .any(|peer| peer.kind == "allstarlink" && peer.node.as_deref() == Some("2000"));
        (
            observed
                .domain
                .fixture_status_fields(scope, None, Target::Metadata),
            observed
                .domain
                .fixture_status_fields(scope, Some(event), Target::Member(Kind::Event)),
            peer_attached,
        )
    };

    let before = at(9, 29, 59);
    let start = at(9, 30, 0);
    let warning = at(9, 31, 0);
    let end = at(9, 32, 0);

    engine.pump(before, true).unwrap();
    engine.pump(start, true).unwrap();
    settle(&engine, start);
    // Dial-job completion publishes the redirect. The peer worker independently
    // acknowledges it before the real HAL snapshot can report the attached ingress.
    let deadline = Instant::now() + Duration::from_secs(5);
    let started = loop {
        let (started, _, peer_attached) = observe();
        if peer_attached {
            break started;
        }
        assert!(
            Instant::now() < deadline,
            "scheduled dial attached its actual peer"
        );
        std::thread::sleep(Duration::from_millis(1));
        engine.pump(start, false).unwrap();
        engine.refresh_domain(None, true);
    };

    engine.pump(warning, true).unwrap();
    settle(&engine, warning);
    let (warned, _, peer_attached) = observe();
    assert!(peer_attached);
    assert_eq!(warned["receiver"]["muted"], true, "warning macro ran");

    engine.pump(end, true).unwrap();
    settle(&engine, end);
    let (ended, event_status, peer_attached) = observe();
    assert!(
        !peer_attached,
        "scheduled disconnect removed the actual peer"
    );
    assert_eq!(event_status.get("issue"), Some(&Value::Null));

    fixture::PEER_DIAL_RESULT.store(1, Ordering::Release);
    let attempt = engine
        .operation(
            LOCAL,
            DigitOperation::new(
                Command {
                    node: "2000".to_owned(),
                    action: LinkAction::Transceive,
                },
                None,
            ),
        )
        .unwrap();
    engine
        .background(
            LOCAL.to_owned(),
            attempt,
            engine.revision.load(Ordering::Acquire),
            false,
        )
        .unwrap();
    settle(&engine, end);
    let (failed, _, peer_attached) = observe();
    assert!(!peer_attached);
    assert_eq!(fixture::PEER_DIAL_RESULT.load(Ordering::Acquire), 0);
    assert_eq!(lifecycle::fixture_stop(), 0);

    let boundary = |clock: RuntimeClock| {
        json!({
            "nominal_wall_seconds":clock.wall_seconds,
            "observed_wall_seconds":clock.wall_seconds,
            "outcome":"completed"
        })
    };
    assert_eq!(
        json!({
            "calendar":ended["calendar"],
            "start":event_status["last_start"],
            "end":event_status["last_end"],
            "warning":event_status["last_warning"],
            "disconnect":ended["last_disconnect"],
            "attached_dial":started["last_dial"],
            "failed_dial":failed["last_dial"]
        }),
        json!({
            "calendar":{"previous_wall_seconds":warning.wall_seconds,"current_wall_seconds":end.wall_seconds},
            "start":boundary(start),
            "end":boundary(end),
            "warning":{"boundary":"end","result":boundary(warning)},
            "disconnect":{"selected_count":1,"removed_count":1,"peer_nodes":["2000"]},
            "attached_dial":{"node":"2000","attached":true},
            "failed_dial":{"node":"2000","attached":false}
        }),
        "cached calendar handoff status must carry actual boundary, disconnect, and dial outcomes"
    );
}

#[test]
fn site_resources_are_never_projected_on_a_radio_port() {
    let sample = crate::management::resources::ResourceSampler::default()
        .poll(1, || None)
        .unwrap();
    let expected = serde_json::to_value(&sample).unwrap();
    let domain = crate::management::live::Domain {
        site_resources: Some(Arc::new(sample)),
        ..Default::default()
    };
    let id = LOCAL.parse().unwrap();
    assert_eq!(
        domain.fixture_status_fields(Scope::Site(id), None, Target::Metadata)["resources"],
        expected
    );
    assert!(
        domain
            .fixture_status_fields(Scope::Port(id), None, Target::Metadata)
            .get("resources")
            .is_none()
    );
}

#[test]
fn registration_observer_discards_an_account_observation_returned_after_replacement() {
    registration_observation_during_reload(true);
}

#[test]
fn registration_observer_rechecks_revision_when_its_account_remains_current() {
    registration_observation_during_reload(false);
}

fn registration_observation_during_reload(replace_account: bool) {
    use crate::{abi, management::AdoptionOutcome};
    use std::{
        ffi::c_void,
        sync::{
            Mutex,
            mpsc::{self, Receiver, Sender},
        },
    };

    type Pause = (Sender<()>, Receiver<()>);
    static PAUSE: Mutex<Option<Pause>> = Mutex::new(None);

    unsafe extern "C" fn observe(
        context: *mut c_void,
        identity: *const abi::rptadv_asl_identity_v1,
        state: *mut u32,
    ) -> i32 {
        // Let the native fixture read the incumbent before pausing its result.
        let result = unsafe { (fixture::asl::PROVIDER.observe.unwrap())(context, identity, state) };
        let pause = PAUSE.lock().ok().and_then(|mut pause| pause.take());
        if let Some((entered, resume)) = pause
            && (result != 0
                || entered.send(()).is_err()
                || resume.recv_timeout(Duration::from_secs(15)).is_err())
        {
            return -1;
        }
        result
    }

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(lifecycle::fixture_stop(), 0);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let configuration = |wire, display_name: &str| {
        fixture::station::prepare(
            &[(LOCAL, "radio", json!({"name":display_name}))],
            &[
                (
                    LOCAL,
                    Kind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (
                    LOCAL,
                    Kind::Allstarlink,
                    "",
                    json!({"node_number":wire,"iax":{"registration_url":""}}),
                ),
            ],
        )
    };
    let mut provider = unsafe { ptr::from_ref(&fixture::asl::PROVIDER).read() };
    provider.observe = Some(observe);
    let mut table = unsafe { fixture::host_descriptor().read() };
    table.asl_provider = Box::leak(Box::new(provider));
    let engine = unsafe {
        lifecycle::fixture_engine(
            configuration(1000, "Radio"),
            Box::leak(Box::new(table)),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    engine.refresh_domain(None, true);
    let initial_selection = engine.run(|host| Ok(host.status_selection())).unwrap();
    let initial_revision = engine.revision.load(Ordering::Acquire);
    let incumbent = engine.modular_observed().domain;
    let (owner, registration) = incumbent.registrations.iter().next().unwrap();
    assert!(registration.registered);
    let generation = registration.generation;

    let (entered, observed) = mpsc::channel();
    let (release, suspended) = mpsc::channel();
    assert!(
        PAUSE
            .lock()
            .unwrap()
            .replace((entered, suspended))
            .is_none()
    );
    let replacement = std::thread::scope(|scope| {
        let delayed = scope.spawn(|| engine.refresh_domain(None, true));
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            lifecycle::reload(
                &engine,
                configuration(if replace_account { 1001 } else { 1000 }, "Renamed radio")
            ),
            Ok(AdoptionOutcome::Confirmed)
        ));
        assert_ne!(engine.revision.load(Ordering::Acquire), initial_revision);
        let selection = engine.run(|host| Ok(host.status_selection())).unwrap();
        assert_eq!(selection != initial_selection, replace_account);
        engine.refresh_domain(None, true);
        let replacement = engine.modular_observed().domain;
        release.send(()).unwrap();
        delayed.join().unwrap();
        replacement
    });

    let after = engine.modular_observed().domain;
    assert_eq!(lifecycle::fixture_stop(), 0);
    let current = &replacement.registrations[owner];
    assert!(current.registered);
    assert_eq!(current.generation != generation, replace_account);
    assert!(Arc::ptr_eq(&after, &replacement));
}

#[test]
fn adoption_diagnostics_report_only_the_class_of_the_failure() {
    use rpt_advanced_core::{config::ConfigError, link::AdmissionError, runtime::RuntimeError};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(lifecycle::fixture_stop(), 0);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let configuration = fixture::station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[(
            LOCAL,
            Kind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    // The fixture descriptor stays alive and captures controller notices until stop.
    let engine = unsafe {
        lifecycle::fixture_engine(
            configuration,
            fixture::host_descriptor(),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let cases = [
        (
            RuntimeError::Config(ConfigError::Structure {
                section: "fixture private resource".into(),
                message: "fixture supplied value".into(),
            }),
            "configuration",
        ),
        (RuntimeError::Preparation, "preparation"),
        (RuntimeError::Busy, "busy"),
        (RuntimeError::Device, "device"),
        (RuntimeError::Restore, "restore"),
        (RuntimeError::Clock, "clock"),
        (RuntimeError::MissingNode, "missing node"),
        (RuntimeError::Rejected, "rejected"),
        (RuntimeError::Unavailable, "unavailable"),
        (RuntimeError::Link(AdmissionError::Denied), "link"),
    ];
    for (error, _) in &cases {
        engine.adoption_error("diagnostic fixture", error);
    }
    let notices: Vec<_> = fixture::SCHEDULER_NOTICES
        .lock()
        .unwrap()
        .iter()
        .filter_map(|notice| {
            notice
                .strip_prefix("configuration adoption failed during diagnostic fixture: ")
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(lifecycle::fixture_stop(), 0);
    assert_eq!(notices, cases.map(|(_, class)| class));
}

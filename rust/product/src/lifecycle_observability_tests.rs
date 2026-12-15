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

thread_local! {
    static CONFIRMATION_STOP: std::cell::Cell<Option<std::sync::mpsc::Sender<()>>> =
        const { std::cell::Cell::new(None) };
}

pub(super) fn wait_for_confirmation_stop(engine: &Engine) {
    let Some(entered) = CONFIRMATION_STOP.take() else {
        return;
    };
    if entered.send(()).is_ok() {
        // Stop closes admission before trying to advance the epoch under this lock.
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.accepting.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn the_status_observer_exits_after_its_unpublished_owner_is_dropped() {
    use std::sync::atomic::AtomicBool;

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // SAFETY: the linked fixture descriptors and callbacks have process lifetime.
    let (services, executor, media) = unsafe {
        super::super::host_components(
            fixture::host_descriptor(),
            fixture::control_descriptor(),
            rptadv_file_adapter::rptadv_file_adapter_descriptor().cast(),
            rptadv_speech_adapter::rptadv_speech_adapter_descriptor().cast(),
        )
    }
    .unwrap();
    let engine = Arc::new(Engine::new(
        services,
        executor,
        Instant::now(),
        Arc::clone(&media.activity),
        Arc::new(AtomicBool::new(true)),
    ));
    engine.start_domain_observer();
    let observer = engine.jobs.lock().unwrap().pop().unwrap();
    let owner = Arc::downgrade(&engine);
    drop(engine);

    let deadline = Instant::now() + Duration::from_secs(3);
    while !observer.is_finished() {
        assert!(
            Instant::now() < deadline,
            "status observer retained its owner"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    observer.join().unwrap();
    assert!(owner.upgrade().is_none());
}

#[test]
fn a_saturated_fault_epoch_keeps_recovery_inhibited() {
    use crate::management::{Runtime as _, native::NativeRuntime};
    use rpt_advanced_core::runtime::RuntimeError;

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(lifecycle::fixture_stop(), 0);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let configuration = || fixture::station::prepare(&[], &[]);
    let engine = unsafe {
        lifecycle::fixture_engine(
            configuration(),
            fixture::host_descriptor(),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let incumbent = engine.modular_observed().active_revision.unwrap();

    // Seed the counter immediately before exhaustion, then use the real inhibit transition.
    engine.management_state.state.lock().unwrap().0 = u64::MAX - 1;
    engine.inhibit_modular();
    assert_eq!(engine.fault_epoch(), u64::MAX);
    assert!(engine.management_state.gate.load(Ordering::Acquire));

    let runtime = NativeRuntime::new(Arc::clone(&engine));
    let mut prepared = runtime
        .prepare(&configuration(), "recovery-at-epoch-limit")
        .unwrap();
    assert_eq!(prepared.fault_epoch, engine.fault_epoch());
    runtime
        .prepare_credentials(&mut prepared, &Default::default())
        .unwrap();
    assert_eq!(engine.apply_modular(prepared), Err(RuntimeError::Restore));

    let observed = engine.modular_observed();
    assert_eq!(
        observed.active_revision.as_deref(),
        Some(incumbent.as_str())
    );
    assert!(engine.management_state.gate.load(Ordering::Acquire));
    assert!(!observed.status_ready);
    assert!(!engine.permits_modular_save(&incumbent));
    assert_eq!(lifecycle::fixture_stop(), 0);
}

#[test]
fn shutdown_during_native_confirmation_cannot_publish_the_new_revision() {
    use rpt_advanced_core::runtime::RuntimeError;
    use std::sync::mpsc;

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(lifecycle::fixture_stop(), 0);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let configuration = |gain| {
        fixture::station::prepare(
            &[(LOCAL, "1000", json!({}))],
            &[
                (
                    LOCAL,
                    Kind::Interface,
                    "",
                    json!({"audio":{"device_identifier":"usb"}}),
                ),
                (LOCAL, Kind::RxAudio, "", json!({"output_gain_db":gain})),
            ],
        )
    };
    let engine = unsafe {
        lifecycle::fixture_engine(
            configuration(0),
            fixture::host_descriptor(),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let incumbent = engine.modular_observed().active_revision.unwrap();
    let held = engine.enter().unwrap();
    let (entered, entering) = mpsc::channel();
    CONFIRMATION_STOP.set(Some(entered));
    let stopping = std::thread::spawn(move || {
        entering
            .recv_timeout(Duration::from_secs(5))
            .ok()
            .map(|()| lifecycle::fixture_stop())
    });

    let adoption = lifecycle::reload(&engine, configuration(-6));
    let observed = engine.modular_observed();
    CONFIRMATION_STOP.set(None);
    drop(held);
    let stopped = stopping.join().unwrap();

    assert_eq!(adoption, Err(RuntimeError::Restore));
    assert_eq!(
        observed.active_revision.as_deref(),
        Some(incumbent.as_str())
    );
    assert!(!observed.status_ready);
    assert_eq!(stopped, Some(0));
}

#[test]
fn an_observation_captured_before_first_port_confirmation_cannot_replace_live_status() {
    use crate::{abi, management::AdoptionOutcome};
    use rpt_advanced_core::config::resources::candidate::ResourceId;
    use std::{cell::RefCell, ffi::c_void, sync::mpsc};

    type ClockCut = (Box<dyn Fn() -> bool>, mpsc::Sender<()>, mpsc::Receiver<()>);
    thread_local! {
        static CLOCK_CUT: RefCell<Option<ClockCut>> = const { RefCell::new(None) };
    }

    unsafe extern "C" fn local_time(
        context: *mut c_void,
        wall_seconds: i64,
        result: *mut abi::rptadv_local_time_v1,
    ) -> i32 {
        let reached = CLOCK_CUT.with_borrow(|cut| cut.as_ref().is_some_and(|(ready, ..)| ready()));
        if reached
            && let Some((_, entered, resume)) = CLOCK_CUT.take()
            && (entered.send(()).is_err() || resume.recv_timeout(Duration::from_secs(10)).is_err())
        {
            return -1;
        }
        // SAFETY: pass the unchanged live callback arguments to the fixture clock.
        unsafe {
            ((*fixture::host_descriptor()).local_time.unwrap())(context, wall_seconds, result)
        }
    }

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(lifecycle::fixture_stop(), 0);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let mut table = unsafe { fixture::host_descriptor().read() };
    table.local_time = Some(local_time);
    let engine = unsafe {
        lifecycle::fixture_engine(
            fixture::station::prepare(&[], &[]),
            Box::leak(Box::new(table)),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let incumbent = engine.modular_observed();
    assert!(incumbent.status_ready && incumbent.active_revision.is_some());
    assert!(incumbent.owners.is_empty());
    let previous_generation = engine.revision.load(Ordering::Acquire);
    let station: ResourceId = LOCAL.parse().unwrap();

    std::thread::scope(|scope| {
        let (entered, before_confirmation) = mpsc::channel();
        let (confirm, resume_confirmation) = mpsc::channel();
        let owner = Arc::clone(&engine);
        let adoption = scope.spawn(move || {
            let expected = Arc::clone(&owner);
            CLOCK_CUT.replace(Some((
                Box::new(move || {
                    let current = expected.revision.load(Ordering::Acquire);
                    current != previous_generation && expected.current(current)
                }),
                entered,
                resume_confirmation,
            )));
            lifecycle::reload(
                &owner,
                fixture::station::prepare(
                    &[(LOCAL, "1000", json!({}))],
                    &[(
                        LOCAL,
                        Kind::Interface,
                        "",
                        json!({"audio":{"device_identifier":"usb"}}),
                    )],
                ),
            )
        });
        before_confirmation
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        let awaiting = engine.modular_observed();
        assert_eq!(awaiting.active_revision, incumbent.active_revision);
        assert!(awaiting.owners.is_empty());
        let generation = engine.revision.load(Ordering::Acquire);
        assert_ne!(generation, previous_generation);
        assert!(engine.current(generation));
        let (selection, owner) = engine
            .run(move |host| Ok((host.status_selection(), host.handoff_owner(LOCAL))))
            .unwrap();
        assert!(selection.is_empty() && owner.is_some());

        let (entered, publishing) = mpsc::channel();
        let (publish, resume_publish) = mpsc::channel();
        let engine = &engine;
        let delayed = scope.spawn(move || {
            CLOCK_CUT.replace(Some((Box::new(|| true), entered, resume_publish)));
            engine.refresh_domain(None, false);
        });
        publishing.recv_timeout(Duration::from_secs(5)).unwrap();
        confirm.send(()).unwrap();
        assert_eq!(adoption.join().unwrap(), Ok(AdoptionOutcome::Confirmed));

        engine.refresh_domain(None, false);
        let current = engine.modular_observed();
        assert_eq!(engine.revision.load(Ordering::Acquire), generation);
        assert_ne!(current.active_revision, incumbent.active_revision);
        assert_eq!(current.owners.get(&station).copied(), owner);
        assert!(current.domain.ports.contains_key(&station));
        publish.send(()).unwrap();
        delayed.join().unwrap();

        assert!(Arc::ptr_eq(
            &engine.modular_observed().domain,
            &current.domain
        ));

        // Suspend the read during clock sampling while an inhibited station
        // recovers. A probe must not report the old revision as newly ready.
        engine.inhibit_modular();
        let (entered, sampled) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let probe = scope.spawn(move || {
            CLOCK_CUT.replace(Some((Box::new(|| true), entered, resume)));
            engine.modular_observed()
        });
        sampled.recv_timeout(Duration::from_secs(5)).unwrap();
        let recovered = lifecycle::reload(engine, fixture::station::prepare(&[], &[]));
        release.send(()).unwrap();
        let stale = probe.join().unwrap();
        assert_eq!(recovered, Ok(AdoptionOutcome::Confirmed));
        assert_eq!(stale.active_revision, current.active_revision);
        assert!(!stale.status_ready);
        let fresh = engine.modular_observed();
        assert_ne!(fresh.active_revision, current.active_revision);
        assert!(fresh.status_ready);
    });
    assert_eq!(lifecycle::fixture_stop(), 0);
}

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
fn mapped_dtmf_feedback_omits_empty_locale_text() {
    use super::mapped_dtmf_response;
    use crate::management::{Effect, maintenance::QueryResult};
    use rpt_advanced_core::messages::{Message, MessageCatalog};

    let english = include_str!("../../../messages/en-US.ftl");
    let replies =
        MessageCatalog::from_sources("fr", english, Some("no-links =\n    .text = { \"\" }"))
            .unwrap();
    let forms = replies.format(&Message::NoLinks).unwrap();
    assert!(forms.text.is_empty());
    assert!(!forms.tts.is_empty());
    assert!(matches!(
        mapped_dtmf_response(Some(forms.text)),
        Effect::Admitted
    ));
    assert!(matches!(mapped_dtmf_response(None), Effect::Admitted));

    let defaults = MessageCatalog::from_sources("en-US", english, None).unwrap();
    let expected = defaults.format(&Message::NoLinks).unwrap().text;
    assert!(matches!(
        mapped_dtmf_response(Some(expected.clone())),
        Effect::Query(QueryResult::Message { text }) if text == expected
    ));
}

#[test]
fn failed_management_workers_release_their_reservation_for_retry() {
    use super::REFUSE_WORKER_START;
    use crate::management::{AdoptionOutcome, Runtime, native::NativeRuntime};

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(lifecycle::fixture_stop(), 0);
    let configuration = |name| {
        fixture::station::prepare(
            &[(LOCAL, "1000", json!({"name":name}))],
            &[(
                LOCAL,
                Kind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            )],
        )
    };
    let engine = unsafe {
        lifecycle::fixture_engine(
            configuration("Incumbent"),
            fixture::host_descriptor(),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let incumbent = engine.modular_observed().active_revision.unwrap();
    REFUSE_WORKER_START.set(true);
    engine.start_domain_observer();
    assert!(!engine.management_state.observing.load(Ordering::Acquire));
    assert!(engine.jobs.lock().unwrap().is_empty());

    let runtime = NativeRuntime::new(Arc::clone(&engine));
    let candidate = configuration("Replacement");
    let prepare = || {
        let mut prepared = runtime.prepare(&candidate, "replacement").unwrap();
        runtime
            .prepare_credentials(&mut prepared, &Default::default())
            .unwrap();
        prepared
    };
    let prepared = prepare();
    REFUSE_WORKER_START.set(true);
    assert_eq!(
        runtime.adopt(prepared).fixture_outcome(),
        AdoptionOutcome::RecoveryRequired
    );
    assert_eq!(
        engine.modular_observed().active_revision.as_deref(),
        Some(incumbent.as_str())
    );
    assert!(engine.jobs.lock().unwrap().is_empty());

    assert_eq!(
        runtime.adopt(prepare()).fixture_outcome(),
        AdoptionOutcome::Confirmed
    );
    assert_eq!(
        engine.modular_observed().active_revision.as_deref(),
        Some("replacement")
    );
    assert!(engine.management_state.observing.load(Ordering::Acquire));
    assert_eq!(lifecycle::fixture_stop(), 0);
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
fn stale_native_dial_completion_does_not_publish_after_a_radio_edit() {
    use crate::{abi, management::AdoptionOutcome};
    use std::{
        ffi::c_void,
        sync::{Mutex, mpsc},
    };

    type Pause = (mpsc::Sender<()>, mpsc::Receiver<()>);
    static PAUSE: Mutex<Option<Pause>> = Mutex::new(None);

    unsafe extern "C" fn originate(
        context: *mut c_void,
        identity: *const abi::rptadv_asl_identity_v1,
        remote: abi::rptadv_peer_bytes_v1,
        endpoint: abi::rptadv_peer_bytes_v1,
        maximum: usize,
        current: abi::rptadv_current_v1,
        current_context: *mut c_void,
        output: *mut *mut c_void,
    ) -> i32 {
        // SAFETY: forward the same typed native request and caller-owned output.
        let result = unsafe {
            (fixture::asl::PROVIDER.originate.unwrap())(
                context,
                identity,
                remote,
                endpoint,
                maximum,
                current,
                current_context,
                output,
            )
        };
        if result == 0 {
            let paused = PAUSE.lock().unwrap().take();
            if let Some((entered, resume)) = paused {
                let _ = entered.send(());
                let _ = resume.recv_timeout(Duration::from_secs(10));
            }
        }
        result
    }

    let _serial = fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(lifecycle::fixture_stop(), 0);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    fixture::PEER_DIAL_RESULT.store(0, Ordering::Release);
    let profile = |name| {
        fixture::station::prepare(
            &[(LOCAL, "1000", json!({"name":name}))],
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
                        "node_number":1000,
                        "static_nodes":{"2000":{"host":"127.0.0.1","port":4569,"source":"127.0.0.1"}},
                        "iax":{"registration_url":""}
                    }),
                ),
            ],
        )
    };
    let mut provider = unsafe { ptr::from_ref(&fixture::asl::PROVIDER).read() };
    provider.originate = Some(originate);
    let mut table = unsafe { fixture::host_descriptor().read() };
    table.context = ptr::without_provenance_mut(1);
    table.asl_provider = Box::leak(Box::new(provider));
    let engine = unsafe {
        lifecycle::fixture_engine(
            profile("Original radio"),
            Box::leak(Box::new(table)),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    let station = LOCAL.parse().unwrap();
    let snapshot = engine.modular_observed();
    let generation = snapshot.owners[&station];
    let selection = engine.run(|host| Ok(host.status_selection())).unwrap();
    let drops = fixture::PEER_DROPS.load(Ordering::Acquire);
    let dial = || {
        engine.execute(
            LOCAL.into(),
            DigitOperation::new(
                Command {
                    action: LinkAction::Transceive,
                    node: "2000".into(),
                },
                None,
            ),
        )
    };

    let (entered, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    *PAUSE.lock().unwrap() = Some((entered, resume));
    std::thread::scope(|scope| {
        let blocked = scope.spawn(dial);
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        let result = lifecycle::reload(&engine, profile("Renamed radio"));
        release.send(()).unwrap();
        assert_eq!(result, Ok(AdoptionOutcome::Confirmed));
        assert_eq!(
            blocked.join().unwrap(),
            Err(rpt_advanced_core::runtime::RuntimeError::Rejected)
        );
    });
    assert_eq!(fixture::PEER_DROPS.load(Ordering::Acquire), drops + 1);
    assert!(engine.run(|host| Ok(host.status_selection())).unwrap() == selection);
    engine.refresh_domain(None, false);
    let status = engine.modular_observed();
    assert_ne!(status.owners[&station], generation);
    assert!(status.domain.ports[&station].last_dial.is_none());
    assert!(status.domain.ports[&station].peers.is_empty());

    dial().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        engine.pump(engine.clock(), false).unwrap();
        engine.refresh_domain(None, false);
        let status = engine.modular_observed();
        let port = &status.domain.ports[&station];
        if let Some(receipt) = &port.last_dial {
            assert_eq!(receipt.node, "2000");
            assert!(receipt.attached);
            assert!(
                port.peers
                    .iter()
                    .any(|peer| peer.node.as_deref() == Some("2000"))
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the fresh dial did not publish its receipt"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(lifecycle::fixture_stop(), 0);
    assert_eq!(fixture::PEER_DROPS.load(Ordering::Acquire), drops + 2);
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
    // Capture the same three owners as an outbound ASL dial awaiting its ingress receipt.
    let station = LOCAL.parse().unwrap();
    let capture_dial = || {
        let admission = engine.media_admission(engine.revision.load(Ordering::Acquire));
        engine
            .run(move |host| {
                Ok(crate::host::status::PendingAslDial {
                    station,
                    account: host.asl_account(station)?.identity(),
                    generation: host.handoff_owner(LOCAL).unwrap(),
                    admission,
                })
            })
            .unwrap()
    };
    let in_flight = capture_dial();
    let incumbent = engine.modular_observed().domain;
    let (owner, registration) = incumbent.registrations.iter().next().unwrap();
    assert!(registration.registered);
    let generation = registration.generation;

    let pause_registration = || {
        let (entered, observed) = mpsc::channel();
        let (release, suspended) = mpsc::channel();
        assert!(
            PAUSE
                .lock()
                .unwrap()
                .replace((entered, suspended))
                .is_none()
        );
        (observed, release)
    };
    std::thread::scope(|scope| {
        let (observed, release) = pause_registration();
        let sampler = scope.spawn(|| engine.refresh_domain(None, true));
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        // Simulate withdrawing only the published owner while an observation is pending.
        let removed = engine
            .management_state
            .state
            .lock()
            .unwrap()
            .1
            .owners
            .remove(&station)
            .unwrap();
        release.send(()).unwrap();
        sampler.join().unwrap();
        assert!(
            engine
                .management_state
                .state
                .lock()
                .unwrap()
                .1
                .owners
                .insert(station, removed)
                .is_none()
        );
        assert!(Arc::ptr_eq(&engine.modular_observed().domain, &incumbent));
    });

    let (observed, release) = pause_registration();
    let replacement = std::thread::scope(|scope| {
        let delayed = scope.spawn(|| engine.refresh_domain(None, true));
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        use crate::management::{Runtime as _, native::NativeRuntime};

        let incumbent_dial = capture_dial();
        let finishing = capture_dial();
        let runtime = NativeRuntime::new(engine.clone());
        let candidate = configuration(if replace_account { 1001 } else { 1000 }, "Renamed radio");
        let mut prepared = runtime
            .prepare(&candidate, "edit-registration-observation")
            .unwrap();
        runtime
            .prepare_credentials(&mut prepared, &Default::default())
            .unwrap();
        let attempt = prepared.radio.attempt();
        let clock = engine.clock();
        // Observe the normal gap between network APPLY and the Core generation handoff.
        let (admitted, same_station, account_visible, last) = engine
            .run(move |host| {
                host.record_asl_dial(incumbent_dial, LOCAL, "4000", true);
                assert!(host.apply_private_accounts(attempt)?);
                assert!(host.step_network_accounts(attempt, 1)?);
                let generation = finishing.generation;
                let admitted = finishing.admission.current();
                let same_station = host.handoff_owner(LOCAL) == Some(generation);
                let account_visible = host.asl_account(station).is_ok();
                host.record_asl_dial(finishing, LOCAL, "2500", false);
                let owners = [(station, generation)].into();
                let domain = host.live_domain(&owners, clock)?;
                let last = domain.ports[&station]
                    .last_dial
                    .as_ref()
                    .map(|row| (row.node.clone(), row.attached));
                Ok((admitted, same_station, account_visible, last))
            })
            .unwrap();
        assert!(admitted && same_station);
        assert_eq!(account_visible, !replace_account);
        let expected = if replace_account {
            ("4000", true)
        } else {
            ("2500", false)
        };
        assert_eq!(last, Some((expected.0.into(), expected.1)));
        assert!(matches!(
            engine.apply_modular(prepared),
            Ok(AdoptionOutcome::Confirmed)
        ));
        assert_ne!(engine.revision.load(Ordering::Acquire), initial_revision);
        let selection = engine.run(|host| Ok(host.status_selection())).unwrap();
        assert_eq!(selection != initial_selection, replace_account);
        let current = capture_dial();
        let wrong_station = capture_dial();
        assert!(current.admission.current() && wrong_station.admission.current());
        assert!(!in_flight.admission.current());
        engine
            .run(move |host| {
                host.record_asl_dial(current, LOCAL, "3000", false);
                assert_ne!(
                    host.handoff_owner(fixture::station::SITE),
                    Some(wrong_station.generation)
                );
                host.record_asl_dial(wrong_station, fixture::station::SITE, "2500", true);
                host.record_asl_dial(in_flight, LOCAL, "2000", true);
                Ok(())
            })
            .unwrap();
        // The fast station poll can run before this revision's first registration poll.
        let registration = |domain: &crate::management::live::Domain| {
            domain.fixture_status_fields(
                Scope::Port(station),
                Some(owner.1),
                Target::Member(Kind::Allstarlink),
            )["registration"]
                .clone()
        };
        engine.refresh_domain(None, false);
        let first = engine.modular_observed().domain;
        assert_eq!(
            first.ports[&station].last_dial.as_ref().unwrap().node,
            "3000"
        );
        assert_eq!(
            registration(&first),
            json!({"state":"unavailable", "permanent_links_paused":false})
        );

        engine.refresh_domain(None, true);
        let replacement = engine.modular_observed().domain;
        let verified = registration(&replacement);
        assert_eq!(verified["state"], "registered");
        assert_eq!(verified["registered"], true);
        assert_eq!(
            verified["generation"],
            replacement.registrations[owner].generation
        );
        release.send(()).unwrap();
        delayed.join().unwrap();
        replacement
    });

    let after = engine.modular_observed().domain;
    let current = &replacement.registrations[owner];
    assert!(current.registered);
    assert_eq!(current.generation != generation, replace_account);
    let last = after.ports[&station].last_dial.as_ref().unwrap();
    assert_eq!(last.node, "3000");
    assert!(!last.attached);
    assert!(Arc::ptr_eq(&after, &replacement));

    if !replace_account {
        let sample = crate::management::resources::ResourceSampler::default()
            .poll(engine.elapsed_ms(), || None)
            .unwrap();
        let sample = Arc::new(sample);
        fixture::CONTROL_SUBMIT_MODE.store(1, Ordering::Release);
        engine.refresh_domain(Some(sample.clone()), true);
        assert_eq!(fixture::CONTROL_SUBMIT_MODE.load(Ordering::Acquire), 0);
        assert!(Arc::ptr_eq(&engine.modular_observed().domain, &replacement));

        engine.refresh_domain(Some(sample.clone()), false);
        let retained = engine.modular_observed();
        std::thread::scope(|scope| {
            let (observed, release) = pause_registration();
            let delayed = scope.spawn(|| engine.refresh_domain(None, true));
            observed.recv_timeout(Duration::from_secs(5)).unwrap();
            let generation = engine.revision.load(Ordering::Acquire);
            assert!(engine.current(generation));
            // Simulate only the lifecycle revision advance while the same
            // native registration, station owners, and active revision remain selected.
            engine.revision.fetch_add(1, Ordering::AcqRel);
            assert!(!engine.current(generation));
            release.send(()).unwrap();
            delayed.join().unwrap();
        });
        let after_advance = engine.modular_observed();
        assert_eq!(after_advance.owners, retained.owners);
        assert_eq!(after_advance.active_revision, retained.active_revision);
        assert!(Arc::ptr_eq(&after_advance.domain, &retained.domain));

        engine.refresh_domain(Some(sample.clone()), true);
        assert!(!Arc::ptr_eq(
            &engine.modular_observed().domain,
            &retained.domain
        ));

        std::thread::scope(|scope| {
            let (observed, release) = pause_registration();
            let delayed = scope.spawn(|| engine.refresh_domain(None, true));
            observed.recv_timeout(Duration::from_secs(5)).unwrap();
            engine.inhibit_modular();
            release.send(()).unwrap();
            delayed.join().unwrap();
        });

        let retained = engine.modular_observed();
        assert!(!retained.status_ready);
        assert!(retained.domain.ports.is_empty());
        assert!(Arc::ptr_eq(
            retained.domain.site_resources.as_ref().unwrap(),
            &sample
        ));
    }
    assert_eq!(lifecycle::fixture_stop(), 0);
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

    // A late account worker must leave the drained control executor untouched.
    fixture::CONTROL_SUBMIT_MODE.store(1, Ordering::Release);
    let late = engine.poll_account_step(|_| Ok(true));
    let unused_submission = fixture::CONTROL_SUBMIT_MODE.swap(0, Ordering::AcqRel);
    assert_eq!(late, Err(RuntimeError::Rejected));
    assert_eq!(
        unused_submission, 1,
        "a stopped account poll submitted control work"
    );
}

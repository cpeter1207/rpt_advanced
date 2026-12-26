//! A provider may return a bad progress record after valid ringing and early media.
use super::*;
use crate::{
    fixture::{self, station},
    lifecycle::{
        SKIP_TICKER_THREAD,
        tests::{fixture_engine_with_media, fixture_stop},
    },
    link::session::tests::{
        State as PeerState, fixture_phone_provider, peer_table, pending_phone_answer,
    },
    management::status::edges::Payload,
    media::text::tests::{SpeechFixture, prompt_preparer},
};
use rpt_advanced_core::{
    command_language::prepare_runtime_action, config::resources::candidate::ResourceKind,
};
use rptadv_private_phone_host::abi as phone_abi;
use serde_json::json;
use std::{ffi::c_void, ptr, sync::Mutex};

#[derive(Clone, Copy)]
struct Report {
    frames: usize,
    ringing: u32,
    status: u32,
    rate: u32,
    sample: f32,
}

const MEDIA: Report = Report {
    frames: 1,
    ringing: 0,
    status: 0,
    rate: 8000,
    sample: 0.25,
};
static SCRIPT: Mutex<(Report, u32)> = Mutex::new((MEDIA, 0));
struct LateAnswer {
    at_readiness: bool,
    stop: std::sync::mpsc::SyncSender<()>,
    owner: Arc<Engine>,
    peer: Arc<Mutex<PeerState>>,
}
impl LateAnswer {
    fn stop_admission(&self) -> bool {
        if self.stop.send(()).is_err() {
            return false;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.owner.current(1) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }
}

static LATE_ANSWER: Mutex<Option<LateAnswer>> = Mutex::new(None);
static OPS: phone_abi::rptadv_phone_provider_v2 = phone_abi::rptadv_phone_provider_v2 {
    begin: Some(begin),
    poll: Some(poll),
    cancel: Some(cancel),
    ..*fixture_phone_provider()
};

// The fixture owns one pending handle at a time under the lifecycle lock.
unsafe extern "C" fn begin(
    _: *mut c_void,
    _: *const u8,
    _: *const u8,
    _: u64,
    _: phone_abi::rptadv_peer_bytes_v1,
    _: usize,
    pending: *mut *mut c_void,
) -> i32 {
    unsafe { pending.write(ptr::from_ref(&SCRIPT).cast_mut().cast()) };
    0
}

unsafe extern "C" fn poll(
    _: *mut c_void,
    _: *mut c_void,
    progress: *mut phone_abi::rptadv_phone_progress_v1,
    peer: *mut *mut c_void,
) -> i32 {
    // SAFETY: Product supplies a live progress record and its caller-owned PCM buffer.
    let sample = SCRIPT.lock().unwrap().0;
    let progress = unsafe { &mut *progress };
    let mut pending = LATE_ANSWER.lock().unwrap();
    if let Some(answer) = pending.as_ref() {
        if !answer.at_readiness && !answer.stop_admission() {
            return -1;
        }
        let handle = Box::new(Arc::clone(&answer.peer));
        if !answer.at_readiness {
            pending.take();
        }
        progress.final_status = 200;
        // SAFETY: peer_table adopts this fixture handle and destroys it on release.
        unsafe { peer.write(Box::into_raw(handle).cast()) };
        return 0;
    }
    drop(pending);
    progress.frames = sample.frames;
    progress.ringing = sample.ringing;
    progress.final_status = sample.status;
    progress.sample_rate = sample.rate;
    unsafe {
        peer.write(ptr::null_mut());
        if progress.capacity != 0 {
            progress.pcm.write(sample.sample);
        }
    }
    // The private provider returns an error with the final call status on a refused dial.
    if (300..=699).contains(&sample.status) {
        -1
    } else {
        1
    }
}

unsafe extern "C" fn ready(context: *mut c_void, peer: *mut c_void) -> i32 {
    // SAFETY: this handle still belongs to the fixture peer table.
    let result = unsafe { peer_table(true, true, true).peer_ready.unwrap()(context, peer) };
    if result > 0
        && let Some(answer) = LATE_ANSWER.lock().unwrap().take()
        && !answer.stop_admission()
    {
        return -1;
    }
    result
}

unsafe extern "C" fn cancel(_: *mut c_void, _: *mut c_void) {
    SCRIPT.lock().unwrap().1 += 1;
}

fn dial_station(speech: Option<Arc<SpeechFixture>>) -> (Arc<Engine>, impl Drop) {
    assert_eq!(fixture_stop(), 0);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let local = station::LOCAL;
    let mut rows = vec![(
        local,
        ResourceKind::Interface,
        "",
        json!({"audio":{"device_identifier":"usb"}}),
    )];
    if speech.is_some() {
        rows.push((
            local,
            ResourceKind::TelemetrySettings,
            "",
            json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
        ));
    }
    let config = station::prepare(&[(local, "1000", json!({}))], &rows);
    // SAFETY: these process-lifetime descriptors are the ordinary station test providers.
    let engine = unsafe {
        fixture_engine_with_media(
            config,
            fixture::host_descriptor(),
            fixture::control_descriptor(),
            None,
            None,
            speech.map(prompt_preparer),
        )
    }
    .unwrap();
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = fixture_stop();
        }
    }
    (engine, Stop)
}

impl Host {
    pub(crate) fn fixture_reject_unready_phone_dial(
        &mut self,
        local: &str,
        number: &str,
        owner: &Arc<Engine>,
        permit: ActionPermit,
        revision: u64,
    ) -> Result<(), RuntimeError> {
        let plan = self.radio_preparation.active_plan(local)?;
        let confirmed = Arc::clone(&plan.phone.as_ref().unwrap().confirmed);
        let pending = self.phone_dials.len();
        let failures = self.phone_failures.len();
        let dial = |host: &mut Host| {
            host.begin_phone_dial(
                local.to_owned(),
                number,
                Arc::downgrade(owner),
                permit.clone(),
                revision,
                true,
            )
        };
        let port = local.parse().unwrap();
        let swap_account = |host: &mut Host, account| {
            let policy = host
                .radio_preparation
                .active
                .0
                .get_mut(&port)
                .unwrap()
                .phone
                .as_mut()
                .unwrap();
            std::mem::replace(&mut policy.account, account)
        };
        let account = swap_account(self, station::SITE.parse().unwrap());
        let result = dial(self);
        swap_account(self, account);
        assert_eq!(result, Err(RuntimeError::Rejected));

        assert!(confirmed.swap(false, Ordering::AcqRel));
        let result = dial(self);
        confirmed.store(true, Ordering::Release);
        assert_eq!(result, Err(RuntimeError::Rejected));

        self.radio_preparation
            .active_plan(local)?
            .progress
            .fixture_poison_attempts();
        let result = dial(self);
        self.radio_preparation
            .active_plan(local)?
            .progress
            .fixture_clear_attempts_poison();
        assert_eq!(result, Err(RuntimeError::Preparation));
        assert_eq!(self.phone_dials.len(), pending);
        assert_eq!(self.phone_failures.len(), failures);
        Ok(())
    }

    pub(crate) fn fixture_check_unanswered_phone_dial(&mut self, clock: RuntimeClock) {
        let mut pending = self.phone_dials.pop_back().unwrap();
        assert!(matches!(pending.phase, Phase::Dialing(_)));
        assert!(pending.activity.is_some());
        let station = self.radio_preparation.active_plan(&pending.local).unwrap();
        assert_eq!(station.phone_activity.epoch() & 1, 1);
        assert_eq!(
            self.publish_phone_dial(&mut pending, clock),
            Err(RuntimeError::Rejected)
        );
        assert!(matches!(pending.phase, Phase::Dialing(_)));
        self.phone_dials.push_back(pending);
    }
}

#[test]
fn malformed_progress_retires_an_outgoing_dial_after_valid_early_media() {
    check_dial_endings(
        [
            Report {
                frames: MAXIMUM_FRAMES + 1,
                ..MEDIA
            },
            Report {
                ringing: 2,
                ..MEDIA
            },
            Report {
                status: 199,
                ..MEDIA
            },
            Report {
                status: 700,
                ..MEDIA
            },
            Report {
                rate: 7999,
                ..MEDIA
            },
            Report {
                rate: 48001,
                ..MEDIA
            },
            Report {
                sample: f32::NAN,
                ..MEDIA
            },
        ]
        .map(DialEnding::Provider),
        false,
    );
}

#[test]
fn a_busy_response_and_an_unanswered_dial_release_progress_and_report_once() {
    check_dial_endings(
        [
            DialEnding::Provider(Report {
                status: 486,
                frames: 0,
                rate: 0,
                ..MEDIA
            }),
            DialEnding::Deadline,
        ],
        true,
    );
}

#[test]
fn early_media_and_an_unconfirmed_answer_retire_independently_on_the_same_port() {
    check_dial_endings([DialEnding::AlongsideAnswer], true);
}

#[test]
fn shutdown_cancels_in_flight_dial_progress_without_failure_audio() {
    let (start, started) = std::sync::mpsc::sync_channel(0);
    std::thread::scope(|scope| {
        let stop = scope.spawn(move || {
            started.recv().unwrap();
            fixture_stop()
        });
        check_dial_endings([DialEnding::Shutdown(start)], true);
        assert_eq!(stop.join().unwrap(), 0);
    });
}

#[test]
fn an_answer_during_the_last_dial_poll_cannot_survive_shutdown() {
    shutdown_during_answer(false);
}

#[test]
fn establishment_during_shutdown_acknowledges_the_answer_without_publishing_the_call() {
    shutdown_during_answer(true);
}

fn shutdown_during_answer(at_readiness: bool) {
    let (stop, started) = std::sync::mpsc::sync_channel(0);
    std::thread::scope(|scope| {
        let stopped = scope.spawn(move || {
            started.recv_timeout(Duration::from_secs(30)).unwrap();
            fixture_stop()
        });
        check_dial_endings(
            [DialEnding::AnswerDuringShutdown { stop, at_readiness }],
            true,
        );
        assert_eq!(stopped.join().unwrap(), 0);
    });
}

enum DialEnding {
    AlongsideAnswer,
    Provider(Report),
    Deadline,
    Shutdown(std::sync::mpsc::SyncSender<()>),
    AnswerDuringShutdown {
        stop: std::sync::mpsc::SyncSender<()>,
        at_readiness: bool,
    },
}

fn check_dial_endings<const N: usize>(endings: [DialEnding; N], report: bool) {
    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    let (engine, _stop) = dial_station(None);
    let local = station::LOCAL;
    let owner = Arc::clone(&engine);
    let at = engine.clock();
    engine
        .run(move |host| {
            let mut companion = matches!(endings.as_slice(), [DialEnding::AlongsideAnswer])
                .then(|| crate::link::session::tests::private_phone_peer_on(local));
            let account = DialAccount {
                port: local.parse().unwrap(),
                binding: "dddddddd-dddd-4ddd-8ddd-dddddddddddd".parse().unwrap(),
                identity: companion.as_ref().map_or_else(
                    || rpt_advanced_core::link::PhoneAccountId::new("phone").unwrap(),
                    |(io, _)| io.phone_account().unwrap().clone(),
                ),
                generation: companion.as_ref().map_or(7, |(io, _)| io.generations().0),
            };
            let action =
                prepare_runtime_action(&json!({"action":"phone_dial","parameter":"01852"}))
                    .unwrap();
            let (_, LinkEffect::PhoneDial(_, permit)) =
                host.runtime
                    .management_action(account.port, "operator", &action, at)?
            else {
                panic!("expected admitted outgoing dial")
            };
            let registry = super::super::phone_progress::Registry::new(true)?;
            let generation = host.handoff_owner(local).unwrap();
            assert!(owner.current(1));
            // SAFETY: all callback tables have process lifetime; only the three scripted entries
            // receive dial traffic, and the static script remains valid even during unwinding.
            let mut table = peer_table(true, true, true);
            table.phone_provider = ptr::from_ref(&OPS).cast();
            table.peer_ready = Some(ready);
            let table = Box::leak(Box::new(table));
            let services = unsafe { crate::services::HostServices::open(table) }.unwrap();
            for ending in endings {
                let presentation = registry.begin(
                    permit.clone(),
                    &owner,
                    1,
                    Arc::new(std::sync::atomic::AtomicBool::new(true)),
                )?;
                let id = presentation.id();
                let mut attempt = Pending {
                    local: local.into(),
                    account: account.clone(),
                    engine: Arc::downgrade(&owner),
                    permit: permit.clone(),
                    revision: 1,
                    deadline: None,
                    isolation: None,
                    activity: None,
                    report,
                    phase: Phase::Dialing(services.begin_phone(&account, "01852").unwrap()),
                    presentation,
                    failure_status: 0,
                    observed_generation: Some(generation),
                    observed_phase: "dialing",
                    _operator_wait: None,
                };
                let idle = Report {
                    frames: 0,
                    rate: 0,
                    ..MEDIA
                };
                SCRIPT.lock().unwrap().0 = idle;
                assert!(!attempt.ready()?);
                assert_eq!(attempt.status_observation().3["phase"], "dialing");
                assert!(!attempt.presentation.needs_reader());

                SCRIPT.lock().unwrap().0 = Report { ringing: 1, ..idle };
                for _ in 0..2 {
                    assert!(!attempt.ready()?);
                    assert_eq!(attempt.status_observation().3["phase"], "ringing");
                    assert!(attempt.presentation.needs_reader());
                }
                SCRIPT.lock().unwrap().0 = MEDIA;
                assert!(!attempt.ready()?);
                assert_eq!(attempt.status_observation().3["phase"], "early_media");
                let mut late_peer = None;
                let at_readiness = matches!(
                    &ending,
                    DialEnding::AnswerDuringShutdown {
                        at_readiness: true,
                        ..
                    }
                );
                let (expected_status, expected_terminal) = match ending {
                    DialEnding::AlongsideAnswer => {
                        let (io, peer) = companion.take().unwrap();
                        let answered = registry.begin(
                            permit.clone(),
                            &owner,
                            1,
                            Arc::new(std::sync::atomic::AtomicBool::new(true)),
                        )?;
                        answered.end();
                        let other_id = answered.id();
                        assert_ne!(id, other_id);
                        assert!(attempt.presentation.needs_reader());
                        host.phone_dials.extend([
                            attempt,
                            Pending {
                                local: local.into(),
                                account: account.clone(),
                                engine: Arc::downgrade(&owner),
                                permit: permit.clone(),
                                revision: 1,
                                deadline: Some(Instant::now() + Duration::from_secs(2)),
                                isolation: None,
                                activity: None,
                                report,
                                phase: Phase::Answered(Some(io)),
                                presentation: answered,
                                failure_status: 0,
                                observed_generation: Some(generation),
                                observed_phase: "answered",
                                _operator_wait: None,
                            },
                        ]);
                        host.poll_phone_dials(at);
                        let owners = [(account.port, generation)].into();
                        let snapshot = host.live_domain(&owners, at)?;
                        let progress = &snapshot.ports[&account.port].phone_progress;
                        assert_eq!(progress.len(), 2);
                        assert_eq!(progress[&id.to_string()].1["phase"], "early_media");
                        assert_eq!(progress[&other_id.to_string()].1["phase"], "answered");
                        assert_eq!(peer.lock().unwrap().drops, 0);
                        SCRIPT.lock().unwrap().0 = Report {
                            status: 486,
                            ..idle
                        };
                        host.poll_phone_dials(at);
                        let snapshot = host.live_domain(&owners, at)?;
                        let progress = &snapshot.ports[&account.port].phone_progress;
                        assert_eq!(progress.len(), 1);
                        assert_eq!(progress[&other_id.to_string()].1["phase"], "answered");
                        assert_eq!(peer.lock().unwrap().drops, 0);
                        peer.lock().unwrap().fail_ready = true;
                        host.poll_phone_dials(at);
                        assert_eq!(peer.lock().unwrap().drops, 1);
                        assert!(host.phone_dials.is_empty());
                        continue;
                    }
                    DialEnding::Provider(last) => {
                        SCRIPT.lock().unwrap().0 = last;
                        (Some(last.status), "phone_patch.dial_failed")
                    }
                    DialEnding::Deadline => {
                        // Drive the first serialized turn at the existing signaling deadline.
                        attempt.deadline = Some(Instant::now());
                        (Some(408), "phone_patch.dial_failed")
                    }
                    DialEnding::Shutdown(start) => {
                        assert!(attempt.current());
                        start.send(()).unwrap();
                        let stop_deadline = Instant::now() + Duration::from_secs(5);
                        while owner.current(1) {
                            assert!(
                                Instant::now() < stop_deadline,
                                "stop did not close admission"
                            );
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        // Observe the signaling deadline in this turn after stop cut admission.
                        attempt.deadline = Some(Instant::now());
                        (None, "phone_patch.dial_cancelled")
                    }
                    DialEnding::AnswerDuringShutdown { stop, at_readiness } => {
                        assert!(attempt.current());
                        let peer = pending_phone_answer(local);
                        late_peer = Some(Arc::clone(&peer));
                        assert!(
                            LATE_ANSWER
                                .lock()
                                .unwrap()
                                .replace(LateAnswer {
                                    at_readiness,
                                    stop,
                                    owner: Arc::clone(&owner),
                                    peer,
                                })
                                .is_none()
                        );
                        (None, "phone_patch.dial_cancelled")
                    }
                };
                let notices = fixture::NOTICE_COUNT.load(Ordering::Relaxed);
                let prior = SCRIPT.lock().unwrap().1;
                let presentation = Arc::clone(&attempt.presentation);
                host.phone_dials.push_back(attempt);
                host.poll_phone_dials(at);
                assert!(host.phone_dials.is_empty());
                assert!(!presentation.needs_reader());
                assert_eq!(SCRIPT.lock().unwrap().1, prior + 1);
                if let Some(peer) = late_peer {
                    assert!(!owner.current(1));
                    assert_eq!(peer.lock().unwrap().drops, 1);
                }
                if report {
                    assert_eq!(
                        host.phone_failures.len(),
                        usize::from(expected_status.is_some())
                    );
                    assert_eq!(
                        host.phone_failures
                            .front()
                            .map(|failure| (failure.status, failure.local.as_str())),
                        expected_status.map(|status| (status, local))
                    );
                    assert_eq!(fixture::NOTICE_COUNT.load(Ordering::Relaxed), notices + 1);
                    assert!(host.phone_calls.outgoing_sources(local).next().is_none());
                    host.poll_phone_dials(at);
                    assert!(host.phone_failures.is_empty());
                    assert_eq!(fixture::NOTICE_COUNT.load(Ordering::Relaxed), notices + 1);
                    assert_eq!(SCRIPT.lock().unwrap().1, prior + 1);
                }
                let (lost, edges) = host.status_edges.drain();
                assert!(!lost);
                let mut terminal = edges
                    .into_iter()
                    .filter_map(|e| match e.payload {
                        Payload::PhoneProgress {
                            generation: observed,
                            kind,
                            value,
                            ..
                        } if observed == id => Some((e.port, e.generation, kind, value)),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                if at_readiness {
                    assert_eq!(
                        terminal.remove(0),
                        (
                            account.port,
                            generation,
                            "phone_patch.dial_progress",
                            Some(json!({"direction":"outgoing","phase":"answered"}))
                        )
                    );
                }
                assert_eq!(
                    terminal,
                    [(account.port, generation, expected_terminal, None)]
                );
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(fixture_stop(), 0);
}

#[test]
fn deferred_phone_commands_do_not_affect_a_successor_station_or_call() {
    use crate::lifecycle::tests::{dispatch_effect, reload};
    use crate::management::AdoptionOutcome;

    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    let (engine, _stop) = dial_station(None);
    let local = station::LOCAL;
    let controls = || {
        [
            json!({"action":"phone_dial","parameter":"01852"}),
            json!({"action":"phone_hangup","parameter":"all"}),
        ]
        .map(|value| {
            let at = engine.clock();
            engine
                .run(move |host| {
                    let action = prepare_runtime_action(&value).unwrap();
                    host.runtime
                        .management_action(local.parse().unwrap(), "operator", &action, at)
                        .map(|(_, effect)| effect)
                })
                .unwrap()
        })
    };
    let old_revision = 1;
    assert!(engine.current(old_revision));
    let before_reload = controls();
    let held = controls();
    let successor = station::prepare(
        &[(local, "1000", json!({"name":"Renamed station"}))],
        &[(
            local,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    assert_eq!(reload(&engine, successor), Ok(AdoptionOutcome::Confirmed));
    let revision = 2;
    assert!(engine.current(revision));
    assert!(!engine.current(old_revision));

    let at = engine.clock();
    let reply = engine
        .run(move |host| {
            let (io, _) = crate::link::session::tests::private_phone_peer_on(local);
            let source = host.phone_calls.admit(io, at.now_ms).unwrap();
            Ok(host.phone_reply(&source).unwrap())
        })
        .unwrap();
    // The old queue turn is stale. Resubmitting its effects in the current turn
    // must still honor the separately retired station command owner.
    for (turn, pair) in [(old_revision, before_reload), (revision, held)] {
        for effect in pair {
            assert_eq!(
                dispatch_effect(&engine, local, effect, turn),
                Err(RuntimeError::Rejected)
            );
        }
        assert!(!reply.ended());
        assert_eq!(engine.run(|host| Ok(host.phone_failures.len())).unwrap(), 0);
    }

    let [dial, hangup] = controls();
    // A fresh dial reaches normal account selection, where this station has no account.
    assert_eq!(
        dispatch_effect(&engine, local, dial, revision),
        Err(RuntimeError::Rejected)
    );
    assert_eq!(engine.run(|host| Ok(host.phone_failures.len())).unwrap(), 1);
    dispatch_effect(&engine, local, hangup, revision).unwrap();
    assert!(reply.ended());
}

#[test]
fn queued_phone_failures_expire_with_the_station_revision_before_a_fresh_dial() {
    use crate::lifecycle::tests::reload;
    use crate::management::AdoptionOutcome;

    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    let (engine, _stop) = dial_station(None);
    let local = station::LOCAL;
    let owner = Arc::clone(&engine);
    let at = engine.clock();
    let previous = engine
        .run(move |host| {
            let action =
                prepare_runtime_action(&json!({"action":"phone_dial","parameter":"01852"}))
                    .unwrap();
            let submit =
                |host: &mut Host| -> Result<_, RuntimeError> {
                    let (_, LinkEffect::PhoneDial(number, permit)) = host
                        .runtime
                        .management_action(local.parse().unwrap(), "operator", &action, at)?
                    else {
                        panic!("expected an admitted dial command");
                    };
                    assert_eq!(
                        host.begin_phone_dial(
                            local.into(),
                            &number,
                            Arc::downgrade(&owner),
                            permit.clone(),
                            1,
                            false
                        ),
                        Err(RuntimeError::Rejected)
                    );
                    Ok(permit)
                };
            assert!(owner.current(1));
            let _ = host
                .runtime
                .node(local)
                .unwrap()
                .drain_telemetry_observations();
            let previous = submit(host)?;
            let _ = submit(host)?;
            assert_eq!(host.phone_failures.len(), 2);
            Ok(previous)
        })
        .unwrap();

    // A successful same-station reload pumps once after advancing the revision.
    let config = station::prepare(
        &[(local, "1000", json!({"name":"Renamed station"}))],
        &[(
            local,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    assert_eq!(reload(&engine, config), Ok(AdoptionOutcome::Confirmed));
    let owner = Arc::clone(&engine);
    let at = engine.clock();
    engine
        .run(move |host| {
            assert!(!owner.current(1));
            assert!(owner.current(2));
            assert_eq!(host.phone_failures.len(), 1);
            assert_eq!(host.phone_failures[0].revision, 1);
            let lease = Arc::clone(&host.leases[0].1);
            assert!(lease.lock().unwrap().quiesce());
            let mut owners = lease.lock().unwrap().owners.take().unwrap();
            host.poll_phone_dials(at);
            assert!(host.phone_failures.is_empty());
            assert_eq!(
                host.begin_phone_dial(
                    local.into(),
                    "01852",
                    Arc::downgrade(&owner),
                    previous,
                    1,
                    false
                ),
                Err(RuntimeError::Rejected)
            );
            assert!(host.phone_failures.is_empty());
            owners
                .1
                .acquire()
                .unwrap()
                .state()
                .controller
                .process_audio(false, false, &[], &mut [0.0; 960]);
            let (events, lost, _) = host
                .runtime
                .node(local)
                .unwrap()
                .drain_telemetry_observations();
            assert!(!lost && events.iter().all(|edge| edge.category != "message"));

            let action =
                prepare_runtime_action(&json!({"action":"phone_dial","parameter":"01852"}))
                    .unwrap();
            let (_, LinkEffect::PhoneDial(number, fresh)) =
                host.runtime
                    .management_action(local.parse().unwrap(), "operator", &action, at)?
            else {
                panic!("expected a fresh admitted dial command");
            };
            // Even with a current command, a failure without a live engine must stay silent.
            assert!(fresh.current(Some(owner.elapsed_ms())));
            host.enqueue_phone_failure(local, 408, &fresh, &Weak::new(), 2, None);
            assert_eq!(host.phone_failures.len(), 1);
            host.service_phone_failure();
            assert!(host.phone_failures.is_empty());
            let (events, lost, _) = host
                .runtime
                .node(local)
                .unwrap()
                .drain_telemetry_observations();
            assert!(!lost && events.is_empty());
            assert_eq!(
                host.begin_phone_dial(
                    local.into(),
                    &number,
                    Arc::downgrade(&owner),
                    fresh,
                    2,
                    false
                ),
                Err(RuntimeError::Rejected)
            );
            assert_eq!(host.phone_failures.len(), 1);
            assert_eq!(host.phone_failures[0].revision, 2);
            lease.lock().unwrap().owners = Some(owners);
            Ok(())
        })
        .unwrap();
    assert_eq!(fixture_stop(), 0);
}

#[test]
fn unavailable_phone_dial_reports_once_after_station_telemetry_has_room() {
    use rpt_advanced_core::{
        audio::{PcmRead, PcmStreamReader},
        controller::TelemetryPhase,
    };

    struct EarlierNotice;
    impl PcmStreamReader for EarlierNotice {
        fn render(&mut self, output: &mut [f32]) -> PcmRead {
            output[0] = 0.25;
            PcmRead::FinalSamples(1)
        }
    }

    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    const FAILURE: &str = "The call could not be completed.";
    let speech = Arc::new(SpeechFixture::with_fragment_samples(|text| {
        if text == FAILURE { 0.75 } else { 0.0 }
    }));
    let (engine, _stop) = dial_station(Some(Arc::clone(&speech)));
    let owner = Arc::clone(&engine);
    let local = station::LOCAL;
    let at = engine.clock();
    engine
        .run(move |host| {
            let action =
                prepare_runtime_action(&json!({"action":"phone_dial","parameter":"01852"}))
                    .unwrap();
            let (_, LinkEffect::PhoneDial(number, permit)) =
                host.runtime
                    .management_action(local.parse().unwrap(), "operator", &action, at)?
            else {
                panic!("expected an admitted dial command");
            };

            // A failed allocation can suppress a notice but cannot leave a dial pending.
            host.phone_dials.try_reserve(1).unwrap();
            assert_eq!(host.phone_failures.capacity(), 0);
            let mut probe = std::collections::VecDeque::<Failure>::new();
            probe.try_reserve(1).unwrap();
            let bytes = probe.capacity() * size_of::<Failure>();
            drop(probe);
            let rejected_local = local.to_owned();
            let rejected_permit = permit.clone();
            assert_eq!(
                fixture::fail_allocation(bytes, || {
                    host.begin_phone_dial(
                        rejected_local,
                        &number,
                        Arc::downgrade(&owner),
                        rejected_permit,
                        1,
                        false,
                    )
                }),
                Err(RuntimeError::Rejected),
            );
            assert!(host.phone_dials.is_empty() && host.phone_failures.is_empty());

            // Step the actual station TX owner so earlier messages cannot drain between submissions.
            let lease = Arc::clone(&host.leases[0].1);
            assert!(lease.lock().unwrap().quiesce());
            let mut owners = lease.lock().unwrap().owners.take().unwrap();
            for _ in 0..4 {
                host.runtime.queue_rf_voice(
                    local,
                    Box::new(EarlierNotice),
                    Some("Earlier notice"),
                )?;
            }
            assert_eq!(
                host.begin_phone_dial(
                    local.into(),
                    &number,
                    Arc::downgrade(&owner),
                    permit,
                    1,
                    false
                ),
                Err(RuntimeError::Rejected),
                "the station has no registered PhonePatch account"
            );
            for _ in 0..2 {
                host.poll_phone_dials(at);
                assert_eq!(
                    host.phone_failures.len(),
                    1,
                    "one undelivered failure is retained"
                );
            }
            let mut render = |output: &mut [f32]| {
                owners
                    .1
                    .acquire()
                    .unwrap()
                    .state()
                    .controller
                    .process_audio(false, false, &[], output);
            };
            for _ in 0..4 {
                render(&mut [0.0; 12_480]);
            }
            let (events, lost, _) = host
                .runtime
                .node(local)
                .unwrap()
                .drain_telemetry_observations();
            assert!(!lost);
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.phase == TelemetryPhase::Started
                        && event.display_text() == Some("Earlier notice"))
                    .count(),
                4
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.phase == TelemetryPhase::Finished)
                    .count(),
                4
            );
            let mut quiet = [0.0; 960];
            render(&mut quiet);
            assert!(quiet.iter().all(|sample| *sample == 0.0));
            host.poll_phone_dials(at);
            host.poll_phone_dials(at);
            assert!(host.phone_failures.is_empty() && host.phone_dials.is_empty());
            let mut events = Vec::new();
            let mut audible = false;
            let deadline = Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let mut pcm = [0.0; 960];
                render(&mut pcm);
                audible |= pcm.iter().any(|s| s.abs() > 0.0001);
                let (edges, lost, _) = host
                    .runtime
                    .node(local)
                    .unwrap()
                    .drain_telemetry_observations();
                assert!(!lost);
                events.extend(edges.into_iter().filter(|edge| edge.category == "message"));
                if events
                    .iter()
                    .any(|edge| edge.phase == TelemetryPhase::Finished)
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "station failed to render the dial response: {events:?}"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(
                audible,
                "the failure sentence's nonzero marker reached station TX audio"
            );
            let [queued, started, finished] = events.as_slice() else {
                panic!("expected exactly one complete failure announcement: {events:?}");
            };
            assert_eq!(
                [queued.phase, started.phase, finished.phase],
                [
                    TelemetryPhase::Queued,
                    TelemetryPhase::Started,
                    TelemetryPhase::Finished,
                ]
            );
            assert!(
                events
                    .iter()
                    .all(|edge| edge.id == queued.id && edge.audience == "local")
            );
            assert_eq!(queued.display_text(), None);
            assert_eq!(started.display_text(), Some(FAILURE));
            assert_eq!(finished.display_text(), None);
            assert!(
                speech
                    .opened
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|text| text == FAILURE)
            );
            let enter = |host: &mut Host, digits: &str| -> Result<LinkEffect, RuntimeError> {
                use rpt_advanced_core::runtime::dtmf::{DigitEvent, DigitOutcome};

                let clock = owner.clock();
                let mut outcome = None;
                for digit in digits.chars() {
                    outcome = host.runtime.digit(local, DigitEvent::Digit {
                        digit,
                        now_ms: clock.now_ms,
                    });
                }
                let Some(DigitOutcome::Mapped(input)) = outcome else {
                    panic!("expected the fixture's protected RF command");
                };
                host.runtime.dispatch_mapping(local, input, clock)
            };
            // Admit the real protected RF binding with the disposable test code.
            let hash = "$argon2id$v=19$m=1024,t=2,p=1$Zml4dHVyZTE$B1VnpG+RsPUNLprBqRc964o5W2vBdnP8VyhbqpcwHyE";
            host.runtime.node(local).unwrap().links().configure_admin(hash, hash, 60_000);
            let _ = enter(host, "*8001234#")?;
            let LinkEffect::PhoneDial(number, permit) = enter(host, "*68001852#")? else {
                panic!("expected the protected dial");
            };
            assert!(permit.current(Some(owner.elapsed_ms())));
            assert_eq!(
                host.begin_phone_dial(
                    local.into(),
                    &number,
                    Arc::downgrade(&owner),
                    permit.clone(),
                    1,
                    false,
                ),
                Err(RuntimeError::Rejected)
            );
            assert_eq!(host.phone_failures.len(), 1);
            let _ = host.runtime.node(local).unwrap().drain_telemetry_observations();

            // The port and engine stay current when the operator's grant is cleared.
            host.runtime.node(local).unwrap().links().configure_admin("", "", 0);
            assert!(owner.current(1));
            assert!(!permit.current(Some(owner.elapsed_ms())));
            host.poll_phone_dials(owner.clock());
            assert!(host.phone_failures.is_empty() && host.phone_dials.is_empty());
            let (events, lost, _) = host.runtime.node(local).unwrap().drain_telemetry_observations();
            assert!(!lost && events.iter().all(|edge| edge.phase != TelemetryPhase::Queued));

            lease.lock().unwrap().owners = Some(owners);
            Ok(())
        })
        .unwrap();
    assert_eq!(fixture_stop(), 0);
}

#[test]
fn answered_phone_waits_for_establishment_and_retires_if_the_peer_goes_away() {
    use crate::link::session::tests::{private_phone_peer_on, private_phone_peer_with_call};

    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    let (engine, _stop) = dial_station(None);
    let owner = Arc::clone(&engine);
    let at = engine.clock();
    engine
        .run(move |host| {
            let local = station::LOCAL;
            let port = local.parse().unwrap();
            let action =
                prepare_runtime_action(&json!({"action":"phone_dial","parameter":"01852"}))
                    .unwrap();
            let (_, LinkEffect::PhoneDial(_, permit)) = host
                .runtime
                .management_action(port, "operator", &action, at)?
            else {
                panic!("expected admitted outgoing dial");
            };
            let registry = super::super::phone_progress::Registry::new(true)?;
            let station_generation = host.handoff_owner(local).unwrap();
            let answered = |io: crate::services::PeerIo, deadline| {
                let account = DialAccount {
                    port,
                    binding: "dddddddd-dddd-4ddd-8ddd-dddddddddddd".parse().unwrap(),
                    identity: io.phone_account().unwrap().clone(),
                    generation: io.generations().0,
                };
                let presentation = registry.begin(
                    permit.clone(),
                    &owner,
                    1,
                    Arc::new(std::sync::atomic::AtomicBool::new(true)),
                )?;
                presentation.end();
                Ok::<_, RuntimeError>(Pending {
                    local: local.into(),
                    account,
                    engine: Arc::downgrade(&owner),
                    permit: permit.clone(),
                    revision: 1,
                    deadline: Some(deadline),
                    isolation: None,
                    activity: None,
                    report: true,
                    phase: Phase::Answered(Some(io)),
                    presentation,
                    failure_status: 0,
                    observed_generation: Some(station_generation),
                    observed_phase: "answered",
                    _operator_wait: None,
                })
            };

            #[derive(Clone, Copy)]
            enum Answer {
                WrongPort,
                WrongAccount,
                RetiredGeneration,
                LegacyMedia,
                Current,
            }
            for case in [
                Answer::WrongPort,
                Answer::WrongAccount,
                Answer::RetiredGeneration,
                Answer::LegacyMedia,
                Answer::Current,
            ] {
                let (io, peer) = if matches!(case, Answer::LegacyMedia) {
                    crate::link::session::tests::phone_peer_on(local)
                } else {
                    private_phone_peer_on(local)
                };
                let mut attempt = answered(io, Instant::now() + Duration::from_secs(2))?;
                match case {
                    Answer::WrongPort => attempt.local = station::SECOND_LOCAL.into(),
                    Answer::WrongAccount => {
                        attempt.account.identity =
                            rpt_advanced_core::link::PhoneAccountId::new("other-phone").unwrap();
                    }
                    Answer::RetiredGeneration => attempt.account.generation += 1,
                    Answer::LegacyMedia | Answer::Current => {}
                }
                let checked = attempt.take_answer();
                if matches!(case, Answer::Current) {
                    let io = checked.unwrap().unwrap();
                    assert_eq!(io.local(), local);
                    assert_eq!(peer.lock().unwrap().drops, 0);
                    drop(io);
                } else {
                    assert!(matches!(checked, Err(RuntimeError::Rejected)));
                }
                assert!(matches!(attempt.take_answer(), Err(RuntimeError::Rejected)));
                assert_eq!(peer.lock().unwrap().drops, 1);
            }

            for established in [false, true] {
                // The native SIP owner returns the peer after ACK submission. Its next
                // dialog observation confirms establishment independently of this handoff.
                let (io, peer) = private_phone_peer_on(local);
                let deadline = Instant::now() + Duration::from_secs(2);
                let attempt = answered(io, deadline)?;
                let id = attempt.presentation.id();
                host.phone_dials.push_back(attempt);

                host.poll_phone_dials(at);
                let attempt = host
                    .phone_dials
                    .front_mut()
                    .expect("awaiting native establishment");
                assert_eq!(attempt.deadline, Some(deadline));
                assert_eq!(attempt.status_observation().3["phase"], "answered");
                assert_eq!(peer.lock().unwrap().drops, 0);
                if established {
                    peer.lock().unwrap().ready_without_input = true;
                    assert!(attempt.ready()?);
                    assert!(attempt.deadline.is_none());
                    // An answered peer may wait for the next publication turn. A remote
                    // hangup in that interval must never restart the establishment deadline.
                    peer.lock().unwrap().ready_without_input = false;
                    host.poll_phone_dials(at);
                } else {
                    attempt.deadline = Some(Instant::now());
                    host.recheck_phone_dials();
                }
                assert!(host.phone_dials.is_empty());
                assert_eq!(peer.lock().unwrap().drops, 1);
                assert!(host.phone_calls.outgoing_sources(local).next().is_none());
                assert_eq!(host.phone_failures.len(), 1);
                assert_eq!(
                    host.phone_failures[0].status,
                    if established { 0 } else { 408 }
                );
                let (lost, edges) = host.status_edges.drain();
                assert!(!lost);
                let states: Vec<_> = edges
                    .into_iter()
                    .filter_map(|edge| match edge.payload {
                        Payload::PhoneProgress {
                            generation,
                            kind,
                            value,
                            ..
                        } if generation == id => Some((edge.port, edge.generation, kind, value)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    states,
                    [(port, station_generation, "phone_patch.dial_failed", None)]
                );
                host.poll_phone_dials(at);
                assert!(host.phone_failures.is_empty());
                assert_eq!(peer.lock().unwrap().drops, 1);
            }

            let (first, first_peer) = private_phone_peer_on(local);
            let (second, second_peer) =
                private_phone_peer_with_call(local, b"112233445566778899aabbccddeeff00", 10);
            let deadline = Instant::now() + Duration::from_secs(2);
            let first = answered(first, deadline)?;
            let mut second = answered(second, deadline)?;
            let first_id = first.presentation.id();
            let second_id = second.presentation.id();
            second.observed_generation = None;
            host.record_phone_progress(&first, None);
            host.record_phone_progress(&second, None);
            let (lost, edges) = host.status_edges.drain();
            assert!(!lost);
            let progress_edges: Vec<_> = edges
                .into_iter()
                .filter_map(|edge| match edge.payload {
                    Payload::PhoneProgress {
                        generation,
                        kind,
                        value,
                        ..
                    } => Some((edge.port, edge.generation, generation, kind, value)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                progress_edges,
                [(
                    port,
                    station_generation,
                    first_id,
                    "phone_patch.dial_progress",
                    Some(json!({"direction":"outgoing", "phase":"answered"})),
                )]
            );
            host.phone_dials.extend([first, second]);

            let owners = [(port, station_generation)].into();
            let snapshot = host.live_domain(&owners, at)?;
            let progress = &snapshot.ports[&port].phone_progress;
            assert_eq!(progress.len(), 1);
            assert_eq!(
                progress[&first_id.to_string()],
                (
                    first_id,
                    json!({"direction":"outgoing", "phase":"answered"})
                )
            );
            assert_eq!(second_peer.lock().unwrap().drops, 0);
            host.phone_dials.back_mut().unwrap().observed_generation = Some(station_generation);

            host.poll_phone_dials(at);
            assert_eq!(host.phone_dials.len(), 2);
            assert_eq!(host.phone_dials[0].presentation.id(), second_id);
            assert_eq!(host.phone_dials[1].presentation.id(), first_id);
            assert!(host.phone_failures.is_empty());

            first_peer.lock().unwrap().ready_without_input = true;
            second_peer.lock().unwrap().ready_without_input = true;
            host.poll_phone_dials(at);
            assert_eq!(host.phone_dials.len(), 1);
            assert_eq!(host.phone_dials[0].presentation.id(), first_id);
            assert!(host.phone_dials[0].deadline.is_none());
            assert_eq!(second_peer.lock().unwrap().drops, 1);
            assert_eq!(first_peer.lock().unwrap().drops, 0);
            assert_eq!(host.phone_failures.len(), 1);

            host.poll_phone_dials(at);
            assert!(host.phone_dials.is_empty());
            assert_eq!(first_peer.lock().unwrap().drops, 1);
            assert_eq!(host.phone_failures.len(), 1);
            assert!(host.phone_calls.outgoing_sources(local).next().is_none());

            // Account adoption rechecks this provider's answered call before the
            // successor station publishes. Only the incumbent can report its end.
            let (io, peer) = private_phone_peer_on(local);
            let attempt = answered(io, Instant::now() + Duration::from_secs(2))?;
            let id = attempt.presentation.id();
            host.phone_dials.push_back(attempt);
            let unselected = host.live_domain(&Default::default(), at)?;
            assert!(unselected.ports.is_empty());
            assert_eq!(peer.lock().unwrap().drops, 0);

            let owners = [(port, station_generation)].into();
            let snapshot = host.live_domain(&owners, at)?;
            assert_eq!(
                snapshot.ports[&port].phone_progress[&id.to_string()],
                (id, json!({"direction":"outgoing", "phase":"answered"}))
            );

            host.fixture_reload(
                station::prepare(
                    &[(local, "1000", json!({"name":"Renamed station"}))],
                    &[(
                        local,
                        ResourceKind::Interface,
                        "",
                        json!({"audio":{"device_identifier":"usb"}}),
                    )],
                ),
                at,
            )?;
            let successor = host.handoff_owner(local).unwrap();
            assert_ne!(successor, station_generation);
            assert!(host.phone_dials.is_empty());
            assert_eq!(peer.lock().unwrap().drops, 1);
            let (lost, edges) = host.status_edges.drain();
            assert!(!lost);
            let ended: Vec<_> = edges
                .into_iter()
                .filter_map(|edge| match edge.payload {
                    Payload::PhoneProgress {
                        generation,
                        kind,
                        value,
                        ..
                    } if generation == id => Some((edge.port, edge.generation, kind, value)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                ended,
                [(port, station_generation, "phone_patch.dial_failed", None)]
            );
            let snapshot = host.live_domain(&[(port, successor)].into(), at)?;
            assert!(snapshot.ports[&port].phone_progress.is_empty());
            assert!(matches!(
                host.live_domain(&owners, at),
                Err(RuntimeError::Rejected)
            ));
            Ok(())
        })
        .unwrap();
    assert_eq!(fixture_stop(), 0);
}

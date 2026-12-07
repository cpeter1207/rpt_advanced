//! A provider may return a bad progress record after valid ringing and early media.
use super::*;
use crate::{
    fixture::{self, station},
    lifecycle::{
        SKIP_TICKER_THREAD,
        tests::{fixture_engine_with_media, fixture_stop},
    },
    link::session::tests::{fixture_phone_provider, peer_table},
    management::status::edges::Payload,
    media::text::tests::{SpeechFixture, preparer},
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
    1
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
            speech.map(preparer),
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

#[test]
fn malformed_progress_retires_an_outgoing_dial_after_valid_early_media() {
    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    let (engine, _stop) = dial_station(None);
    let local = station::LOCAL;
    let owner = Arc::clone(&engine);
    let at = engine.clock();
    engine
        .run(move |host| {
            let account = DialAccount {
                port: local.parse().unwrap(),
                binding: "dddddddd-dddd-4ddd-8ddd-dddddddddddd".parse().unwrap(),
                identity: rpt_advanced_core::link::PhoneAccountId::new("phone").unwrap(),
                generation: 7,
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
            let table = Box::leak(Box::new(table));
            let services = unsafe { crate::services::HostServices::open(table) }.unwrap();
            for bad in [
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
            ] {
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
                    report: false,
                    phase: Phase::Dialing(services.begin_phone(&account, "01852").unwrap()),
                    presentation,
                    failure_status: 0,
                    observed_generation: Some(generation),
                    observed_phase: "dialing",
                    _operator_wait: None,
                };
                SCRIPT.lock().unwrap().0 = Report {
                    frames: 0,
                    ringing: 1,
                    rate: 0,
                    ..MEDIA
                };
                assert!(!attempt.ready()?);
                assert_eq!(attempt.status_observation().3["phase"], "ringing");
                SCRIPT.lock().unwrap().0 = MEDIA;
                assert!(!attempt.ready()?);
                assert_eq!(attempt.status_observation().3["phase"], "early_media");
                SCRIPT.lock().unwrap().0 = bad;
                let prior = SCRIPT.lock().unwrap().1;
                host.phone_dials.push_back(attempt);
                host.poll_phone_dials(at);
                assert!(host.phone_dials.is_empty());
                assert_eq!(SCRIPT.lock().unwrap().1, prior + 1);
                let (lost, edges) = host.status_edges.drain();
                assert!(!lost);
                let terminal = edges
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
                assert_eq!(
                    terminal,
                    [(account.port, generation, "phone_patch.dial_failed", None)]
                );
            }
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
            lease.lock().unwrap().owners = Some(owners);
            Ok(())
        })
        .unwrap();
    assert_eq!(fixture_stop(), 0);
}

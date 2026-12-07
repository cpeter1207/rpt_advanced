//! A provider may return a bad progress record after valid ringing and early media.
use super::*;
use crate::{
    fixture::{self, station},
    lifecycle::{
        SKIP_TICKER_THREAD,
        tests::{fixture_engine, fixture_stop},
    },
    link::session::tests::{fixture_phone_provider, peer_table},
    management::status::edges::Payload,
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

#[test]
fn malformed_progress_retires_an_outgoing_dial_after_valid_early_media() {
    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(fixture_stop(), 0);
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    let local = station::LOCAL;
    let config = station::prepare(
        &[(local, "1000", json!({}))],
        &[(
            local,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    // SAFETY: these process-lifetime descriptors are the ordinary station test providers.
    let engine = unsafe {
        fixture_engine(
            config,
            fixture::host_descriptor(),
            fixture::control_descriptor(),
        )
    }
    .unwrap();
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = fixture_stop();
        }
    }
    let _stop = Stop;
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

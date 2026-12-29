use super::*;
use crate::abi as ffi;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

fn setup() -> (Runtime<Audio>, RadioWorker) {
    setup_with_resources(&[])
}

fn setup_with_resources(extra: &[(ResourceKind, Value)]) -> (Runtime<Audio>, RadioWorker) {
    let mut rows = vec![
        (ResourceKind::Radio, json!({"duplex_mode":"full"})),
        (
            ResourceKind::RxSignaling,
            json!({"timing":{"squelch_delay_ms":160}}),
        ),
    ];
    rows.extend_from_slice(extra);
    let (runtime, owners) = audio_owners_with_config(4096, &rows);
    crate::fixture::RADIO_READY.store(0, Ordering::Release);
    // SAFETY: the fixture descriptor and callbacks live for the test process.
    let services = unsafe { HostServices::open(crate::fixture::host_descriptor()) }.unwrap();
    let mut worker = RadioWorker::prepare(
        crate::fixture::station::radio(services, 4096),
        Instant::now(),
        RadioStatus::default(),
        160,
        50,
    )
    .unwrap_or_else(|_| panic!("prepare VAD callback fixture"));
    assert!(worker.attach(owners).is_ok());
    (runtime, worker)
}
fn metadata(
    first: u64,
    count: usize,
    raw: bool,
    admitted: bool,
    burst: u64,
    voice: Option<u64>,
    mode: u32,
) -> crate::abi::UrpNativeReceiveMetadataV2 {
    let mut metadata = crate::fixture::receive_metadata(admitted, first, count as u32);
    metadata.v1.raw_receiver_keyed = u32::from(raw);
    metadata.v1.receiver_keyed = u32::from(admitted);
    metadata.v1.vad_mode = mode;
    metadata.v1.rf_burst_id = burst;
    metadata.v1.vad_preroll_frames = 7680;
    metadata.v1.vad_voice_sample_index = voice.unwrap_or(u64::MAX);
    metadata.v1.vad_voice_active = u32::from(voice.is_some_and(|index| index >= first) && admitted);
    metadata.v1.vad_score = if !raw {
        0.0
    } else if metadata.v1.vad_voice_active != 0 {
        0.9
    } else {
        0.1
    };
    metadata
}
fn deliver(
    worker: &RadioWorker,
    metadata: &crate::abi::UrpNativeReceiveMetadataV2,
    samples: &mut [f32],
) -> i32 {
    // SAFETY: stable contexts and the complete metadata/PCM spans remain alive for this serial call.
    unsafe {
        receive_callback(
            std::ptr::from_ref(&*worker.receive).cast_mut().cast(),
            &metadata.v1,
            samples.as_mut_ptr(),
            samples.len() as u32,
        )
    }
}
fn grant(worker: &RadioWorker, clock: &mut u64, mode: u32) {
    for _ in 0..16 {
        let mut input = [0.25; 960];
        let metadata = metadata(*clock, 960, true, true, 1, Some(*clock + 959), mode);
        assert_eq!(deliver(worker, &metadata, &mut input), 0);
        *clock += 960;
        assert_eq!(tx(worker, &mut [0.0; 960]).0, 0);
    }
}

fn replace_local_provider(worker: &mut RadioWorker, api: ffi::rpcr3_descriptor) {
    let api = Box::leak(Box::new(api));
    // SAFETY: the copied descriptor and its real provider callbacks remain live for both endpoints.
    let (producer, consumer) = unsafe { crate::link::ring::tests::local_with_descriptor(api, 160) };
    let mut update = LocalRingUpdate::prepare(160).unwrap();
    update.transmit.observer = producer.observer();
    update.receive.producer = producer;
    update.transmit.consumer = consumer;
    worker.observer = update.transmit.observer.clone();
    worker.handoff = update.receive.handoff.clone();
    worker.receive.state.get_mut().ring.current = update.receive;
    worker.transmit.ring.get_mut().current = update.transmit;
}

#[test]
fn tagged_provider_write_failure_cancels_receive_admission() {
    unsafe extern "C" fn reject(
        _: *mut ffi::rpcr3_ring,
        _: *const f32,
        _: u64,
        _: u64,
        _: u64,
        _: *const ffi::rpcr3_mute_span,
        _: u32,
        accepted: *mut u64,
    ) -> i32 {
        unsafe { *accepted = 0 };
        -1
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (_runtime, mut worker) = setup();
    // SAFETY: replace one operation while retaining the released allocation/render lifecycle.
    let mut api = unsafe { *ffi::rpcr3_descriptor() };
    api.ring_producer_push_tagged = Some(reject);
    replace_local_provider(&mut worker, api);
    let capture = metadata(0, 960, true, true, 1, Some(959), 1);
    assert_eq!(deliver(&worker, &capture, &mut [0.25; 960]), 0);
    assert_eq!(
        worker.handoff.write_failed_samples.load(Ordering::Acquire),
        960
    );
    assert_eq!(worker.handoff.admission.load(Ordering::Acquire), 0);
    let mut output = [9.0; 960];
    assert_eq!(tx(&worker, &mut output), (0, 0));
    assert_eq!(output, [0.0; 960]);
    drop(worker.stop());
}

#[test]
fn released_tagged_local_constructor_retains_the_vad_reserve() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (producer, mut consumer) =
        // SAFETY: the linked provider retains its descriptor and callback code for this process.
        unsafe { crate::link::ring::tests::local_with_descriptor(ffi::rpcr3_descriptor(), 160) };
    assert_eq!(producer.rate(), 48000);
    assert_eq!(producer.observer().observe().unwrap().reserve_samples, 7680);
    consumer.reset().unwrap();
}
#[test]
fn first_pending_voice_marker_survives_preroll_without_early_keying() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for controls in [0, 7] {
        let (_runtime, worker) = setup();
        let metadata_context = std::ptr::from_ref(&*worker.transmit).cast_mut().cast();
        let mut linked = 99;
        let mut clock = 0;
        let mut played = Vec::new();
        for block in 0..24 {
            assert_eq!(
                // SAFETY: the fixture invokes both endpoints serially with stable contexts.
                unsafe { metadata_callback(metadata_context, controls, &mut linked) },
                0
            );
            assert_eq!(linked, 0);
            assert_eq!(
                // SAFETY: the fixture clock is parked and no receive callback is running.
                unsafe { (*worker.receive.state.get()).elapsed_samples },
                clock
            );
            let granted = block >= 3;
            let mut input = [if block == 0 { 0.375 } else { 0.125 }; 960];
            let metadata = metadata(clock, 960, true, granted, 1, granted.then_some(3839), 1);
            assert_eq!(deliver(&worker, &metadata, &mut input), 0);
            clock += 960;
            {
                // SAFETY: receive has returned and no callback runs concurrently in this fixture.
                let state = unsafe { &*worker.receive.state.get() };
                assert_eq!(state.elapsed_samples, clock);
                assert_eq!(state.next_source_sample, clock);
                assert_eq!(state.source_generation, metadata.v1.generation_id);
                assert_eq!(state.rf_burst_id, 1);
            }
            let mut output = [9.0; 960];
            let (status, keyed) = tx(&worker, &mut output);
            assert_eq!(status, 0);
            if !granted {
                assert_eq!(keyed, 0);
                assert_eq!(output, [0.0; 960]);
                assert!(!worker.receive.status.snapshot().0);
            }
            played.extend_from_slice(&output);
        }
        let first = played
            .iter()
            .position(|s| s.abs() > 0.05)
            .expect("pending onset should play after admission");
        assert!(
            played
                .iter()
                .skip(first)
                .take(64)
                .any(|sample| *sample > 0.3),
            "first retained block must be the onset marker"
        );
        drop(worker.stop());
    }
}

#[test]
fn rapid_rekey_mutes_old_tail_and_retains_new_onset_before_tx_runs() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_runtime, worker) = setup();
    let mut clock = 0;
    for _ in 0..4 {
        let metadata = metadata(clock, 960, true, true, 1, Some(clock + 959), 1);
        assert_eq!(deliver(&worker, &metadata, &mut [0.5; 960]), 0);
        clock += 960;
    }
    let closed = metadata(clock, 480, false, false, 1, None, 1);
    assert_eq!(deliver(&worker, &closed, &mut [0.0; 480]), 0);
    clock += 480;
    let first_new = metadata(clock, 960, true, true, 2, Some(clock + 959), 1);
    assert_eq!(deliver(&worker, &first_new, &mut [-0.375; 960]), 0);
    clock += 960;
    assert_eq!(
        worker.observer.observe().unwrap().available_samples,
        5280,
        "normal RF rekey must not drop initial capture while awaiting TX"
    );
    let mut played = Vec::new();
    for block in 0..24 {
        if block != 0 {
            let metadata = metadata(clock, 960, true, true, 2, Some(clock + 959), 1);
            assert_eq!(deliver(&worker, &metadata, &mut [-0.125; 960]), 0);
            clock += 960;
        }
        let mut output = [9.0; 960];
        assert_eq!(tx(&worker, &mut output).0, 0);
        played.extend_from_slice(&output);
    }
    assert!(
        played.iter().all(|sample| *sample < 0.02),
        "old positive tail must stay muted after rapid rekey"
    );
    assert!(
        played.iter().any(|sample| *sample < -0.3),
        "new burst's first negative marker must survive"
    );
    drop(worker.stop());
}
#[test]
fn partial_and_zero_credit_capture_require_reset_and_a_post_fault_voice() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for zero_credit in [false, true] {
        let (_runtime, worker) = setup();
        let mut clock = 0;
        for count in if zero_credit {
            vec![4096, 4096, 4096, 2112]
        } else {
            vec![4096, 4096, 4096]
        } {
            let metadata = metadata(clock, count, true, false, 1, None, 1);
            assert_eq!(deliver(&worker, &metadata, &mut vec![0.25; count]), 0);
            clock += count as u64;
        }
        let count = if zero_credit { 960 } else { 4096 };
        let failed_end = clock + count as u64;
        let failed_metadata = metadata(clock, count, true, true, 1, Some(failed_end - 1), 1);
        assert_eq!(deliver(&worker, &failed_metadata, &mut vec![0.5; count]), 0);
        assert_eq!(
            worker.handoff.write_failed_samples.load(Ordering::Acquire),
            count as u64
        );
        assert_eq!(worker.handoff.admission.load(Ordering::Acquire), 0);
        assert_eq!(worker.observer.observe().unwrap().available_samples, 14400);
        clock = failed_end;
        let mut output = [9.0; 960];
        assert_eq!(tx(&worker, &mut output), (0, 0));
        assert_eq!(output, [0.0; 960]);
        let stale = metadata(clock, 960, true, true, 1, Some(failed_end - 1), 1);
        assert_eq!(deliver(&worker, &stale, &mut [0.0; 960]), 0);
        clock += 960;
        assert_eq!(
            worker.handoff.admission.load(Ordering::Acquire),
            0,
            "old speech grant cannot admit the new capture epoch"
        );
        let fresh = metadata(clock, 960, true, true, 1, Some(clock + 959), 1);
        assert_eq!(deliver(&worker, &fresh, &mut [0.0; 960]), 0);
        assert_eq!(
            worker.handoff.admission.load(Ordering::Acquire),
            worker.handoff.token.load(Ordering::Acquire)
        );
        assert_ne!(worker.handoff.admission.load(Ordering::Acquire), 0);
        drop(worker.stop());
    }
}
#[test]
fn malformed_source_and_identity_free_error_records_cancel_prior_admission() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for bad in 0..19 {
        let (_runtime, worker) = setup();
        let mut clock = 0;
        grant(&worker, &mut clock, 1);
        let mut metadata = metadata(clock, 960, true, true, 1, Some(clock + 959), 1);
        let mut input = [0.25; 960];
        match bad {
            0 => input[0] = f32::NAN,
            1 => metadata.v1.vad_score = f32::NAN,
            2 => metadata.v1.struct_size -= 1,
            3 => metadata.v1.abi_version = 0,
            4 => metadata.v1.frame_count -= 1,
            5 => metadata.v1.generation_id = 0,
            6 => metadata.v1.first_sample_index += 960,
            7 => {
                metadata.v1.status = -1;
                metadata.v1.generation_id = 0;
                metadata.v1.frame_count = 0;
                metadata.v1.first_sample_index = 0;
            }
            8 => metadata.v1.status = 1,
            9 => metadata.v1.first_sample_index = u64::MAX,
            10 => metadata.v1.raw_receiver_keyed = 2,
            11 => metadata.v1.raw_receiver_keyed = 0,
            12 => metadata.v1.vad_mode = 3,
            13 => metadata.v1.vad_voice_active = 2,
            14 => metadata.v1.vad_score = -0.1,
            15 => metadata.v1.vad_preroll_frames = 0,
            16 => metadata.v1.rf_burst_id = 0,
            17 => metadata.v1.vad_voice_sample_index = clock + 960,
            _ => metadata.v1.vad_score = 1.1,
        }
        let status = if bad == 7 {
            // SAFETY: negative status is the sized cancellation record; it requires no PCM or identity.
            unsafe {
                receive_callback(
                    std::ptr::from_ref(&*worker.receive).cast_mut().cast(),
                    &metadata.v1,
                    std::ptr::null_mut(),
                    0,
                )
            }
        } else {
            deliver(&worker, &metadata, &mut input)
        };
        assert_eq!(status, if matches!(bad, 6 | 7) { 0 } else { -1 });
        let mut output = [9.0; 960];
        assert_eq!(tx(&worker, &mut output), (0, 0), "bad source case {bad}");
        assert_eq!(output, [0.0; 960]);
        drop(worker.stop());
    }
}
#[test]
fn on_hang_admits_zero_pcm_without_an_energy_gate() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_runtime, worker) = setup();
    let first = metadata(0, 960, true, true, 1, Some(959), 2);
    assert_eq!(deliver(&worker, &first, &mut [0.25; 960]), 0);
    let mut clock = 960;
    let mut output = [9.0; 960];
    for _ in 0..20 {
        let mut hang = metadata(clock, 960, true, true, 1, Some(959), 2);
        hang.v1.vad_voice_active = 0;
        hang.v1.vad_score = 0.1;
        assert_eq!(deliver(&worker, &hang, &mut [0.0; 960]), 0);
        clock += 960;
        assert_eq!(tx(&worker, &mut output), (0, 1));
    }
    assert!(output.iter().all(|sample| sample.abs() < 0.000001));
    drop(worker.stop());
}

type Render = unsafe extern "C" fn(*mut ffi::rpcr3_ring, *mut f32, u64, *mut u64) -> i32;
static ORIGINAL_RENDER: OnceLock<Render> = OnceLock::new();
struct RenderGate {
    reached: mpsc::SyncSender<()>,
    resume: mpsc::Receiver<()>,
}
static RENDER_GATE: Mutex<Option<RenderGate>> = Mutex::new(None);
static RENDER_HAD_AUDIO: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn paused_render(
    ring: *mut ffi::rpcr3_ring,
    output: *mut f32,
    count: u64,
    real: *mut u64,
) -> i32 {
    // SAFETY: the copied descriptor retains the real provider and the unchanged writable spans.
    let status = unsafe { ORIGINAL_RENDER.get().unwrap()(ring, output, count, real) };
    let gate = RENDER_GATE.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(gate) = gate {
        // SAFETY: the caller owns count writable samples; the real render has returned.
        let samples = unsafe { std::slice::from_raw_parts(output, count as usize) };
        RENDER_HAD_AUDIO.store(
            samples
                .iter()
                .any(|sample| sample.abs() > 0.05 / crate::link::ring::RING_HEADROOM),
            Ordering::Release,
        );
        if gate.reached.try_send(()).is_err() {
            return -1;
        }
        if gate.resume.recv_timeout(Duration::from_secs(5)).is_err() {
            return -1;
        }
    }
    status
}

fn install_paused_render(worker: &mut RadioWorker) {
    // SAFETY: copy the checked process-lifetime provider descriptor.
    let mut api =
        unsafe { crate::link::ring::checked_descriptor(ffi::rpcr3_descriptor()) }.unwrap();
    ORIGINAL_RENDER.get_or_init(|| api.ring_consumer_render.unwrap());
    api.ring_consumer_render = Some(paused_render);
    replace_local_provider(worker, api);
}

fn during_render(
    worker: &mut RadioWorker,
    change: impl FnOnce(&mut RadioWorker),
) -> (i32, u32, [f32; 960]) {
    let (reached_send, reached_receive) = mpsc::sync_channel(1);
    let (resume_send, resume_receive) = mpsc::sync_channel(1);
    *RENDER_GATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(RenderGate {
        reached: reached_send,
        resume: resume_receive,
    });
    let transmit_context = std::ptr::from_ref(&*worker.transmit).cast_mut() as usize;
    std::thread::scope(|scope| {
        let transmit = scope.spawn(move || {
            let mut output = [9.0; 960];
            let mut keyed = 99;
            let mut ctcss = 99;
            // SAFETY: the worker keeps this box alive; this thread alone owns the serial TX callback.
            let status = unsafe {
                transmit_callback(
                    transmit_context as *mut std::ffi::c_void,
                    output.as_mut_ptr(),
                    960,
                    &mut keyed,
                    &mut ctcss,
                )
            };
            (status, keyed, output)
        });
        struct Release(mpsc::SyncSender<()>);
        impl Drop for Release {
            fn drop(&mut self) {
                let _ = self.0.try_send(());
            }
        }
        let release = Release(resume_send);
        reached_receive
            .recv_timeout(Duration::from_secs(5))
            .expect("old TX must pause after rendering");
        assert!(
            RENDER_HAD_AUDIO.load(Ordering::Acquire),
            "the paused old frame must contain real queued audio"
        );
        change(worker);
        drop(release);
        transmit.join().expect("TX callback finishes after release")
    })
}

#[test]
fn old_tx_render_is_cancelled_after_rx_adopts_and_cancels_a_new_handoff() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, mut worker) = setup();
    install_paused_render(&mut worker);
    let mut clock = 0;
    grant(&worker, &mut clock, 1);
    let next = metadata(clock, 960, true, true, 1, Some(clock + 959), 1);
    assert_eq!(deliver(&worker, &next, &mut [0.25; 960]), 0);
    clock += 960;
    let (status, keyed, output) = during_render(&mut worker, |worker| {
        let generation = runtime.status(0)[0].1.active.unwrap();
        assert!(
            worker
                .update_local_ring(generation, LocalRingUpdate::prepare(160).unwrap())
                .is_none()
        );
        let next = metadata(clock, 960, true, true, 1, Some(clock + 959), 1);
        assert_eq!(deliver(worker, &next, &mut [0.125; 960]), 0);
        let mut cancel = crate::fixture::receive_metadata(false, 0, 0);
        cancel.v1.status = -1;
        cancel.v1.generation_id = 0;
        assert_eq!(
            // SAFETY: sized cancellation is valid without a PCM span or source identity.
            unsafe {
                receive_callback(
                    std::ptr::from_ref(&*worker.receive).cast_mut().cast(),
                    &cancel.v1,
                    std::ptr::null_mut(),
                    0,
                )
            },
            0
        );
    });
    assert_eq!((status, keyed), (0, 0));
    assert_eq!(output, [0.0; 960]);
    drop(worker.stop());
}

#[cfg(target_os = "linux")]
#[test]
fn in_flight_local_audio_cannot_overwrite_a_new_receive_burst_or_cross_operator_mute() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, mut worker) = setup();
    install_paused_render(&mut worker);
    let mut clock = 0;
    grant(&worker, &mut clock, 2);
    let last_voice = clock - 1;
    // Continuous VAD can finish its hang while physical carrier stays open.
    for _ in 0..49 {
        let hang = metadata(clock, 960, true, true, 1, Some(last_voice), 2);
        assert_eq!(deliver(&worker, &hang, &mut [0.25; 960]), 0);
        clock += 960;
        assert_eq!(tx(&worker, &mut [0.0; 960]), (0, 1));
    }
    let hang = metadata(clock, 960, true, true, 1, Some(last_voice), 2);
    assert_eq!(deliver(&worker, &hang, &mut [0.25; 960]), 0);
    clock += 960;
    let first = worker.handoff.status_burst.load(Ordering::Acquire);
    assert_ne!(first, 0);
    let (status, keyed, output) = during_render(&mut worker, |worker| {
        let quiet = metadata(clock, 960, true, false, 1, Some(last_voice), 2);
        assert_eq!(deliver(worker, &quiet, &mut [0.0; 960]), 0);
        clock += 960;
        let voice = metadata(clock, 960, true, true, 1, Some(clock + 959), 2);
        assert_eq!(deliver(worker, &voice, &mut [0.25; 960]), 0);
        clock += 960;
    });
    assert_eq!((status, keyed), (0, 1));
    assert!(output.iter().any(|sample| *sample > 0.05));
    let next = worker.handoff.status_burst.load(Ordering::Acquire);
    assert_eq!(next, first + 1);
    assert_eq!(worker.transmit.receive_release.get_mut().active, None);
    assert_eq!(tx(&worker, &mut [0.0; 960]), (0, 1));
    assert_eq!(worker.transmit.receive_release.get_mut().active, Some(next));

    grant(&worker, &mut clock, 2);
    let voice = metadata(clock, 960, true, true, 1, Some(clock + 959), 2);
    assert_eq!(deliver(&worker, &voice, &mut [0.25; 960]), 0);
    clock += 960;
    let port = station::LOCAL.parse().unwrap();
    let toggle = rpt_advanced_core::command_language::prepare_runtime_action(
        &json!({"action":"rx_mute_toggle","target":"port"}),
    )
    .unwrap();
    let now = RuntimeClock {
        now_ms: clock / 48,
        wall_seconds: 0,
        wall_subsecond_ms: 0,
        civil: None,
    };
    let (status, keyed, output) = during_render(&mut worker, |_| {
        // Both actions complete before the old render returns and the ordinary port gate is open again.
        for _ in 0..2 {
            runtime
                .management_action(port, "operator", &toggle, now)
                .unwrap();
        }
    });
    assert_eq!((status, keyed), (0, 0));
    assert_eq!(output, [0.0; 960]);
    assert!(
        (0..32).any(|_| {
            let voice = metadata(clock, 960, true, true, 1, Some(clock + 959), 2);
            assert_eq!(deliver(&worker, &voice, &mut [0.375; 960]), 0);
            clock += 960;
            let mut output = [0.0; 960];
            tx(&worker, &mut output) == (0, 1) && output.iter().any(|sample| *sample > 0.3)
        }),
        "fresh voice resumes after the operator re-enables receive"
    );
    drop(worker.stop());
}

#[test]
fn raw_false_partial_or_zero_credit_is_a_fault_and_recovers_while_still_unkeyed() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for zero_credit in [false, true] {
        let (_runtime, worker) = setup();
        let mut clock = 0;
        for count in if zero_credit {
            vec![4096, 4096, 4096, 2112]
        } else {
            vec![4096, 4096, 4096]
        } {
            let capture = metadata(clock, count, true, false, 1, None, 1);
            assert_eq!(deliver(&worker, &capture, &mut vec![0.25; count]), 0);
            clock += count as u64;
        }
        let count = if zero_credit { 960 } else { 4096 };
        let falling = metadata(clock, count, false, false, 1, None, 1);
        assert_eq!(deliver(&worker, &falling, &mut vec![0.0; count]), 0);
        clock += count as u64;
        let required = worker.handoff.reset_required.load(Ordering::Acquire);
        assert!(
            required > worker.handoff.reset_ack.load(Ordering::Acquire),
            "capture failure must request reset even after the RF falling edge closed its token"
        );
        assert_eq!(worker.handoff.token.load(Ordering::Acquire) & 1, 0);
        let mut cancel = crate::fixture::receive_metadata(false, 0, 0);
        cancel.v1.status = -1;
        cancel.v1.generation_id = 0;
        assert_eq!(deliver(&worker, &cancel, &mut []), 0);
        assert_eq!(
            worker.handoff.reset_required.load(Ordering::Acquire),
            required,
            "repeated cancellation must not outrun the pending reset acknowledgment"
        );
        assert_eq!(tx(&worker, &mut [9.0; 960]), (0, 0));
        assert_eq!(worker.handoff.reset_ack.load(Ordering::Acquire), required);
        let failed_samples = worker.handoff.write_failed_samples.load(Ordering::Acquire);
        let healthy = metadata(clock, 960, false, false, 1, None, 1);
        assert_eq!(deliver(&worker, &healthy, &mut [0.0; 960]), 0);
        assert_eq!(
            worker.handoff.write_failed_samples.load(Ordering::Acquire),
            failed_samples,
            "unkeyed capture must recover without waiting for another RF rise"
        );
        assert_eq!(worker.observer.observe().unwrap().available_samples, 960);
        drop(worker.stop());
    }
}

#[test]
fn source_generation_change_while_already_unkeyed_requires_quiescent_reset() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_runtime, worker) = setup();
    let first = metadata(0, 960, false, false, 0, None, 1);
    assert_eq!(deliver(&worker, &first, &mut [0.0; 960]), 0);
    let mut changed = metadata(960, 960, false, false, 0, None, 1);
    changed.v1.generation_id = 2;
    assert_eq!(deliver(&worker, &changed, &mut [0.0; 960]), 0);
    let required = worker.handoff.reset_required.load(Ordering::Acquire);
    assert!(
        required > worker.handoff.reset_ack.load(Ordering::Acquire),
        "a changed tagged source generation requires reset even when RF was already closed"
    );
    assert_eq!(tx(&worker, &mut [9.0; 960]), (0, 0));
    assert_eq!(worker.handoff.reset_ack.load(Ordering::Acquire), required);
    let mut healthy = metadata(1920, 960, false, false, 0, None, 1);
    healthy.v1.generation_id = 2;
    assert_eq!(deliver(&worker, &healthy, &mut [0.0; 960]), 0);
    assert_eq!(
        worker.handoff.write_failed_samples.load(Ordering::Acquire),
        0
    );
    assert_eq!(worker.observer.observe().unwrap().available_samples, 960);
    drop(worker.stop());
}

#[test]
fn reopened_radio_stream_cannot_inherit_previous_speech_admission() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_runtime, worker) = setup();
    let mut clock = 0;
    grant(&worker, &mut clock, 1);
    assert_ne!(worker.handoff.admission.load(Ordering::Acquire), 0);
    let status = worker.receive.status.clone();
    let owners = worker.stop().expect("stopped stream returns both owners");
    // SAFETY: the fixture descriptor and callbacks live for the test process.
    let services = unsafe { HostServices::open(crate::fixture::host_descriptor()) }.unwrap();
    let mut reopened = RadioWorker::prepare(
        crate::fixture::station::radio(services, 4096),
        Instant::now(),
        status,
        160,
        50,
    )
    .unwrap_or_else(|_| panic!("prepare reopened VAD stream"));
    assert!(reopened.attach(owners).is_ok());
    let mut output = [9.0; 960];
    assert_eq!(tx(&reopened, &mut output), (0, 0));
    assert_eq!(output, [0.0; 960]);
    let pending = metadata(0, 960, true, false, 1, None, 1);
    assert_eq!(deliver(&reopened, &pending, &mut [0.375; 960]), 0);
    assert_eq!(tx(&reopened, &mut output), (0, 0));
    assert_eq!(output, [0.0; 960]);
    assert_eq!(reopened.observer.observe().unwrap().available_samples, 960);
    drop(reopened.stop());
}

#[test]
fn absent_callback_context_or_metadata_never_retains_an_admitted_tail() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    assert_eq!(
        // SAFETY: absent context/metadata and an empty PCM span require no dereference.
        unsafe {
            receive_callback(
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            )
        },
        -1
    );
    let (_runtime, worker) = setup();
    let mut clock = 0;
    grant(&worker, &mut clock, 1);
    let mut input = [0.25; 960];
    // SAFETY: the live callback context and writable PCM are valid; metadata is deliberately absent.
    let status = unsafe {
        receive_callback(
            std::ptr::from_ref(&*worker.receive).cast_mut().cast(),
            std::ptr::null(),
            input.as_mut_ptr(),
            960,
        )
    };
    assert_eq!(status, -1);
    let mut output = [9.0; 960];
    assert_eq!(tx(&worker, &mut output), (0, 0));
    assert_eq!(output, [0.0; 960]);
    drop(worker.stop());
}

#[test]
fn vad_fault_waits_for_successful_reset_and_cannot_grant_without_a_voice_stamp() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_runtime, worker) = setup();
    let mut clock = 0;
    for count in [4096, 4096, 4096, 2112, 960] {
        let capture = metadata(clock, count, true, false, 1, None, 1);
        assert_eq!(deliver(&worker, &capture, &mut vec![0.25; count]), 0);
        clock += count as u64;
    }
    assert_eq!(
        worker.handoff.write_failed_samples.load(Ordering::Acquire),
        960
    );
    let pending = metadata(clock, 960, true, true, 1, Some(clock + 959), 1);
    assert_eq!(deliver(&worker, &pending, &mut [0.25; 960]), 0);
    clock += 960;
    assert_eq!(
        worker.handoff.pending_reset_dropped.load(Ordering::Acquire),
        960
    );
    let required = worker.handoff.reset_required.load(Ordering::Acquire);
    RadioWorker::fail_next_for_test(TestFailure::Reset);
    let mut output = [9.0; 960];
    assert_eq!(tx(&worker, &mut output), (0, 0));
    assert_eq!(output, [0.0; 960]);
    assert!(worker.handoff.reset_ack.load(Ordering::Acquire) < required);
    assert_eq!(tx(&worker, &mut output), (0, 0));
    assert_eq!(worker.handoff.reset_ack.load(Ordering::Acquire), required);
    let falling = metadata(clock, 960, false, false, 1, None, 1);
    assert_eq!(deliver(&worker, &falling, &mut [0.0; 960]), 0);
    clock += 960;
    assert_eq!(worker.observer.observe().unwrap().available_samples, 960);
    let unstamped = metadata(clock, 960, true, true, 2, None, 1);
    assert_eq!(deliver(&worker, &unstamped, &mut [0.25; 960]), 0);
    assert_eq!(worker.handoff.admission.load(Ordering::Acquire), 0);
    assert_eq!(tx(&worker, &mut output), (0, 0));
    assert_eq!(output, [0.0; 960]);
    drop(worker.stop());
}

thread_local! {
    static MUTE_FAILURE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}
unsafe extern "C" fn rejected_mute(
    _: *mut ffi::rpcr3_ring,
    _: u64,
    _: *const crate::link::ring::MuteSpan,
    _: u32,
    accepted: *mut u32,
) -> i32 {
    // SAFETY: the typed ring client supplies a complete writable interval-credit output.
    unsafe { *accepted = 0 };
    if MUTE_FAILURE.get() == 1 { -1 } else { 0 }
}

#[test]
fn falling_edge_mute_errors_and_missing_credit_cancel_the_grant_and_reset() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for failure in [1, 2] {
        let (_runtime, mut worker) = setup();
        // SAFETY: the immutable real provider table remains live for the test process.
        let mut api = unsafe { *ffi::rpcr3_descriptor() };
        api.ring_producer_mute = Some(rejected_mute);
        replace_local_provider(&mut worker, api);
        let mut clock = 0;
        grant(&worker, &mut clock, 1);
        MUTE_FAILURE.set(failure);
        let falling = metadata(clock, 960, false, false, 1, None, 1);
        assert_eq!(deliver(&worker, &falling, &mut [0.0; 960]), 0);
        assert_eq!(worker.handoff.admission.load(Ordering::Acquire), 0);
        assert!(
            worker.handoff.reset_required.load(Ordering::Acquire)
                > worker.handoff.reset_ack.load(Ordering::Acquire)
        );
        assert_eq!(
            worker.handoff.write_failed_samples.load(Ordering::Acquire),
            960
        );
        let mut output = [9.0; 960];
        assert_eq!(tx(&worker, &mut output), (0, 0));
        assert_eq!(output, [0.0; 960]);
        drop(worker.stop());
    }
}

#[test]
fn failed_receive_policy_query_returns_the_unactivated_radio_reservation() {
    unsafe extern "C" fn rejected_query(
        _: *mut c_void,
        _: *mut c_void,
        _: *mut ffi::rptadv_radio_control_v1,
        _: ffi::rptadv_text_sink_v1,
        _: *mut c_void,
    ) -> i32 {
        -1
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // SAFETY: copy the complete immutable fixture table, retaining all original callbacks.
    let mut table = unsafe { *crate::fixture::host_descriptor() };
    table.radio_control = Some(rejected_query);
    // SAFETY: the complete table remains alive until its copied typed service and radio drop.
    let services = unsafe { HostServices::open(&table) }.unwrap();
    let before = crate::fixture::RADIO_DROPS.load(Ordering::Acquire);
    let failure = RadioWorker::prepare(
        crate::fixture::station::radio(services, 4096),
        Instant::now(),
        RadioStatus::default(),
        160,
        50,
    )
    .err()
    .expect("invalid policy must prevent activation");
    assert!(matches!(
        &failure,
        PrepareFailure::Reservation(Error::Operation, _)
    ));
    assert_eq!(crate::fixture::RADIO_DROPS.load(Ordering::Acquire), before);
    drop(failure);
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(Ordering::Acquire),
        before + 1
    );
}

static CANCELLED_RENDER: OnceLock<Render> = OnceLock::new();
thread_local! {
    static CANCEL_DURING_RENDER: std::cell::Cell<*mut c_void> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}
unsafe extern "C" fn cancelling_render(
    ring: *mut ffi::rpcr3_ring,
    output: *mut f32,
    count: u64,
    real: *mut u64,
) -> i32 {
    // SAFETY: preserve the real provider handle and complete writable render span.
    let status = unsafe { CANCELLED_RENDER.get().unwrap()(ring, output, count, real) };
    let context = CANCEL_DURING_RENDER.replace(std::ptr::null_mut());
    if !context.is_null() {
        let mut cancellation = crate::fixture::receive_metadata(false, 0, 0);
        cancellation.v1.status = -1;
        cancellation.v1.generation_id = 0;
        // SAFETY: the test keeps the separate RX context alive through this serial cancellation.
        let result =
            unsafe { receive_callback(context, &cancellation.v1, std::ptr::null_mut(), 0) };
        if result != 0 {
            return result;
        }
    }
    status
}

#[test]
fn same_ring_rx_cancellation_during_render_mutes_the_completed_tx_frame() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_runtime, mut worker) = setup();
    // SAFETY: copy the immutable provider descriptor and retain its real callback code.
    let mut api = unsafe { *ffi::rpcr3_descriptor() };
    assert!(
        CANCELLED_RENDER
            .set(api.ring_consumer_render.unwrap())
            .is_ok()
    );
    api.ring_consumer_render = Some(cancelling_render);
    replace_local_provider(&mut worker, api);
    let mut clock = 0;
    grant(&worker, &mut clock, 1);
    let capture = metadata(clock, 960, true, true, 1, Some(clock + 959), 1);
    assert_eq!(deliver(&worker, &capture, &mut [0.25; 960]), 0);
    CANCEL_DURING_RENDER.set(std::ptr::from_ref(&*worker.receive).cast_mut().cast());
    let mut output = [9.0; 960];
    assert_eq!(tx(&worker, &mut output), (0, 0));
    assert_eq!(output, [0.0; 960]);
    assert!(CANCEL_DURING_RENDER.get().is_null());
    drop(worker.stop());
}

fn received_echo_dials(speech_latched: bool, explicit_hash: bool) -> (Vec<String>, Vec<String>) {
    use rpt_advanced_core::runtime::{dtmf::DigitOutcome, links::LinkEffect};

    // The EchoLink target requires an enabled port with a free station slot.
    let (mut runtime, worker) = setup_with_resources(&[(
        ResourceKind::Echolink,
        json!({"enabled":true,"callsign":"N0CALL-R","node_number":123456,"max_stations":1}),
    )]);
    let mut first = 0_u64;
    let mut chunk = |raw: bool, frequencies: Option<(f32, f32)>| {
        let mut pcm = std::array::from_fn::<_, 960, _>(|offset| {
            frequencies.map_or(0.0, |(row, column)| {
                let phase = std::f32::consts::TAU * (first + offset as u64) as f32 / 48_000.0;
                0.031 * ((row * phase).sin() + (column * phase).sin())
            })
        });
        let admitted = raw && speech_latched;
        let info = metadata(
            first,
            pcm.len(),
            raw,
            admitted,
            1,
            admitted.then_some(959),
            1,
        );
        assert_eq!(deliver(&worker, &info, &mut pcm), 0);
        assert_eq!(tx(&worker, &mut [0.0; 960]).0, 0);
        first += 960;
    };
    chunk(true, None);
    let symbols = if explicit_hash {
        "*33009999#"
    } else {
        "*33009999"
    };
    for (index, symbol) in symbols.chars().enumerate() {
        if index > 0 {
            for _ in 0..3 {
                chunk(true, None);
            }
        }
        let tone = match symbol {
            '*' => (941.0, 1209.0),
            '3' => (697.0, 1477.0),
            '0' => (941.0, 1336.0),
            '9' => (852.0, 1477.0),
            '#' => (941.0, 1477.0),
            _ => unreachable!(),
        };
        for _ in 0..4 {
            chunk(true, Some(tone));
        }
    }
    if explicit_hash {
        for _ in 0..3 {
            chunk(true, None);
        }
    }
    let keyed = runtime.node(station::LOCAL).unwrap().drain_digits();
    chunk(false, None);
    chunk(false, None);
    let released = runtime.node(station::LOCAL).unwrap().drain_digits();

    let mut collect = |events: Vec<_>| {
        let mut dials = Vec::new();
        for event in events {
            if let Some(DigitOutcome::Mapped(input)) = runtime.digit(station::LOCAL, event) {
                let clock = RuntimeClock {
                    now_ms: first / 48,
                    wall_seconds: 0,
                    wall_subsecond_ms: 0,
                    civil: None,
                };
                let LinkEffect::Connect(dial) = runtime
                    .dispatch_mapping(station::LOCAL, input, clock)
                    .unwrap()
                else {
                    panic!("expected an RF connect operation");
                };
                dials.push(dial.remote().to_owned());
            }
        }
        dials
    };
    let dials = (collect(keyed), collect(released));
    drop(worker.stop());
    assert!(runtime.stop(first / 48));
    dials
}

#[test]
fn latched_rf_connect_finishes_once_on_hash_or_actual_receiver_release() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (while_keyed, on_release) = received_echo_dials(true, false);
    assert!(while_keyed.is_empty());
    assert_eq!(on_release, ["3009999"]);
    let (while_keyed, on_release) = received_echo_dials(true, true);
    assert_eq!(while_keyed, ["3009999"]);
    assert!(on_release.is_empty());
}

#[test]
fn raw_qualified_rf_keypad_finishes_on_release_without_speech_onset() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (while_keyed, on_release) = received_echo_dials(false, false);
    assert!(while_keyed.is_empty());
    assert_eq!(
        on_release,
        ["3009999"],
        "a raw-qualified RF keypad command must survive an unlatched speech gate"
    );
}

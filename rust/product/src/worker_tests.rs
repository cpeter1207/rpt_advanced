use super::*;
use crate::{fixture::station, services::HostServices};
use rpt_advanced_core::{
    config::resources::candidate::ResourceKind,
    media::{FileRequest, MediaError, PreparedAudio, SpeechRequest},
    runtime::{
        DeviceHandoff, GenerationSettings, NativeFilePreparer, NativeSpeechPreparer,
        PreparedAdapter, Runtime, RuntimeClock, RuntimeError,
    },
};
use serde_json::{Value, json};

struct Media;
impl NativeFilePreparer for Media {
    fn file(&self, _: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Err(MediaError::Unavailable)
    }
}
impl NativeSpeechPreparer for Media {
    fn speech(&self, _: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
        Err(MediaError::Unavailable)
    }
}
impl rpt_advanced_core::runtime::NativeMediaPreparer for Media {
    fn station(
        &self,
        _: &str,
        _: u64,
    ) -> Result<Box<dyn rpt_advanced_core::media::StationMediaSession>, MediaError> {
        Ok(Box::new(EmptyStation))
    }
}
struct EmptyStation;
impl rpt_advanced_core::media::StationMediaSession for EmptyStation {
    fn register_program(
        &mut self,
        _: rpt_advanced_core::media::MediaProgram,
        _: bool,
    ) -> Result<Box<dyn rpt_advanced_core::audio::PcmStreamReader>, MediaError> {
        Ok(Box::new(EmptyStream))
    }
    fn start(&mut self) -> Result<(), MediaError> {
        Ok(())
    }
}
struct EmptyStream;
impl rpt_advanced_core::audio::PcmStreamReader for EmptyStream {
    fn render(&mut self, _: &mut [f32]) -> rpt_advanced_core::audio::PcmRead {
        rpt_advanced_core::audio::PcmRead::Pending
    }
}
struct Device;
impl DeviceHandoff for Device {
    fn quiesce(&mut self) -> bool {
        true
    }
    fn close(&mut self) {}
    fn open(&mut self, _: &GenerationSettings) -> bool {
        true
    }
}
fn audio_owners() -> (Runtime<Audio>, AudioOwners) {
    audio_owners_with_maximum(8)
}
fn audio_owners_with_maximum(maximum: usize) -> (Runtime<Audio>, AudioOwners) {
    audio_owners_with_config(maximum, &[])
}
fn audio_owners_with_config(
    maximum: usize,
    rows: &[(ResourceKind, Value)],
) -> (Runtime<Audio>, AudioOwners) {
    let mut runtime = Runtime::idle();
    configure_audio(&mut runtime, maximum, rows, 0);
    let owners = runtime
        .node(station::LOCAL)
        .unwrap()
        .register_audio()
        .unwrap();
    (runtime, owners)
}

fn configure_audio(
    runtime: &mut Runtime<Audio>,
    maximum: usize,
    rows: &[(ResourceKind, Value)],
    now_ms: u64,
) -> u64 {
    let mut rows: Vec<_> = rows
        .iter()
        .map(|(kind, fields)| (station::LOCAL, *kind, "", fields.clone()))
        .collect();
    if rows
        .iter()
        .all(|(_, kind, _, _)| *kind != ResourceKind::Radio)
    {
        rows.push((
            station::LOCAL,
            ResourceKind::Radio,
            "",
            json!({"duplex_mode":"full"}),
        ));
    }
    let config = station::prepare(&[(station::LOCAL, "1000", json!({}))], &rows);
    let clock = RuntimeClock {
        now_ms,
        wall_seconds: 0,
        wall_subsecond_ms: 0,
        civil: None,
    };
    let plan = runtime
        .prepare_configuration(
            config.runtime().clone(),
            &Media,
            |_, _| {
                let (state, _) =
                    Audio::new(Vec::new(), maximum).map_err(|_| RuntimeError::Preparation)?;
                Ok((
                    PreparedAdapter {
                        remote_commands: None,
                        state,
                        control: (),
                        receive_maximum: maximum,
                        transmit_maximum: maximum,
                    },
                    false,
                ))
            },
            |_, _| Ok(Box::new(Device) as Box<dyn DeviceHandoff>),
            clock,
        )
        .unwrap();
    runtime.adopt_configuration(plan, clock).unwrap();
    runtime
        .confirm_station_replacements(config.runtime())
        .unwrap();
    runtime.status(now_ms)[0].1.active.unwrap()
}

fn worker() -> RadioWorker {
    worker_with_status(RadioStatus::default())
}
fn worker_with_status(status: RadioStatus) -> RadioWorker {
    worker_with_interval(status, 50)
}
fn worker_with_interval(status: RadioStatus, interval_ms: u64) -> RadioWorker {
    crate::fixture::RADIO_READY.store(0, Ordering::Release);
    let services = unsafe { HostServices::open(crate::fixture::host_descriptor()) }.unwrap();
    RadioWorker::prepare(
        station::radio(services, 8),
        Instant::now(),
        status,
        0,
        interval_ms,
    )
    .unwrap_or_else(|failure| panic!("prepare callbacks: {failure:?}"))
}

#[test]
fn transmit_callback_publishes_ptt_state_for_control_snapshot() {
    let status = RadioStatus::default();
    assert_eq!(status.transmit_observation(10), None);
    super::publish_transmit_keyed(Some(&status), Some(true), None);
    assert_eq!(status.transmit_observation(10), Some(true));
    super::publish_transmit_keyed(Some(&status), Some(false), None);
    assert_eq!(status.transmit_observation(10), Some(false));
}

#[cfg(target_os = "linux")]
#[test]
fn transmit_status_reports_ctcss_only_while_ptt_is_requested() {
    use crate::management::status::edges::RadioSignal;

    let status = RadioStatus::default();
    for (keyed, ctcss_policy, ctcss_requested) in [
        (Some(false), Some(true), Some(false)),
        (Some(true), Some(true), Some(true)),
        (Some(true), Some(false), Some(false)),
        (Some(false), Some(true), Some(false)),
        (Some(true), None, None),
        (None, Some(true), None),
        (Some(false), Some(false), Some(false)),
        (None, None, None),
    ] {
        super::publish_transmit_keyed(Some(&status), keyed, ctcss_policy);
        assert_eq!(status.recent_transmit_request(0), keyed);
        assert_eq!(
            status.edges.pop().unwrap().signal,
            RadioSignal::Transmit {
                requested: keyed,
                ctcss_requested,
            }
        );
        assert!(status.edges.pop().is_none());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_transmit_feedback_preserves_independent_readback_and_deduplicates_edges() {
    use crate::abi::{
        URP_RADIO_FEEDBACK_ABI_VERSION, URP_RADIO_FEEDBACK_ACQUISITION_VALID,
        URP_RADIO_FEEDBACK_READBACK_VALID, URP_RADIO_FEEDBACK_REQUEST_VALID,
        URP_RADIO_FEEDBACK_SERVICE_VALID, UrpRadioFeedback,
    };
    use crate::management::status::edges::RadioSignal;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    let mut wire = UrpRadioFeedback {
        struct_size: std::mem::offset_of!(UrpRadioFeedback, programme_buffering) as u32,
        abi_version: URP_RADIO_FEEDBACK_ABI_VERSION,
        generation_id: 5,
        request_id: 9,
        service_generation: 5,
        service_request_id: 9,
        flags: URP_RADIO_FEEDBACK_REQUEST_VALID | URP_RADIO_FEEDBACK_SERVICE_VALID,
        rendered_ptt: 1,
        serviced_ptt: 1,
        // SAFETY: all members of this flat SDK record are scalar values.
        ..unsafe { std::mem::zeroed() }
    };
    let publish = |worker: &RadioWorker, at_ms, wire: &UrpRadioFeedback| {
        let _ = worker.transmit.status.transmit_observation(at_ms);
        // SAFETY: the fixture retains the transmit context and complete SDK record and
        // calls the feedback endpoint serially, as a native provider would.
        unsafe {
            feedback_callback(
                std::ptr::from_ref(&*worker.transmit).cast_mut().cast(),
                wire,
            )
        };
    };

    publish(&worker, 10, &wire);
    assert_eq!(worker.transmit.status.physical_transmit(10), None);
    assert!(worker.transmit.status.edges.pop().is_none());
    assert!(worker.attach(owners).is_ok());
    let status = &worker.transmit.status;

    publish(&worker, 20, &wire);
    let keyed = PhysicalTransmit {
        at_ms: 20,
        rendered: Some(true),
        serviced: Some(true),
        observed: None,
    };
    let assert_edge = |expected: PhysicalTransmit| {
        assert_eq!(status.physical_transmit(expected.at_ms), Some(expected));
        let edge = status.edges.pop().unwrap();
        assert_eq!(edge.at_ms, expected.at_ms);
        assert_eq!(
            edge.signal,
            RadioSignal::PhysicalTransmit {
                rendered: expected.rendered,
                serviced: expected.serviced,
                observed: expected.observed,
            }
        );
    };
    assert_edge(keyed);

    publish(&worker, 30, &wire);
    assert_eq!(
        status.physical_transmit(30),
        Some(PhysicalTransmit { at_ms: 30, ..keyed })
    );
    assert!(status.edges.pop().is_none());

    wire.request_id = 10;
    wire.service_request_id = 10;
    wire.rendered_ptt = 0;
    wire.serviced_ptt = 0;
    wire.flags |= URP_RADIO_FEEDBACK_ACQUISITION_VALID | URP_RADIO_FEEDBACK_READBACK_VALID;
    wire.readback_generation = wire.generation_id;
    wire.readback_request_id = wire.request_id;
    wire.sample_index = 960;
    wire.acquired_sample_index = 912;
    wire.acquisition_age_frames = 48;
    wire.observed_ptt = 1;
    publish(&worker, 40, &wire);
    let released = PhysicalTransmit {
        at_ms: 40,
        rendered: Some(false),
        serviced: Some(false),
        observed: Some(true),
    };
    assert_edge(released);
    assert!(status.edges.pop().is_none());
    assert_eq!(
        status.physical_transmit(40 + radio_feedback::FRESH_MS),
        Some(released)
    );
    assert_eq!(
        status.physical_transmit(41 + radio_feedback::FRESH_MS),
        None
    );

    drop(worker.stop());
    assert!(runtime.stop(0));
}

#[cfg(target_os = "linux")]
#[test]
fn transmit_policy_edges_and_snapshots_share_checked_callback_state() {
    use crate::management::status::edges::RadioSignal;
    use rpt_advanced_core::controller::TransmitPolicyStatus;

    let status = RadioStatus::default();
    assert_eq!(status.recent_transmit_policy(0), None);
    status.transmit_observation(100);
    super::publish_transmit_keyed(Some(&status), Some(false), None);
    assert!(status.edges.pop().is_some());
    let policy = TransmitPolicyStatus {
        inhibited: true,
        timed_out: false,
        traffic_holding: false,
    };
    status.publish_transmit_policy(Some(policy));
    let edge = status.edges.pop().unwrap();
    assert_eq!(edge.at_ms, 100);
    assert_eq!(edge.signal, RadioSignal::TransmitPolicy(Some(policy)));
    assert_eq!(status.recent_transmit_policy(600), Some((100, policy)));
    assert_eq!(status.recent_transmit_policy(601), None);

    status.transmit_observation(201);
    super::publish_transmit_keyed(Some(&status), Some(false), None);
    status.publish_transmit_policy(Some(policy));
    assert!(status.edges.pop().is_none());
    assert_eq!(status.recent_transmit_policy(601), Some((100, policy)));

    super::publish_transmit_keyed(Some(&status), None, None);
    assert_eq!(status.recent_transmit_policy(601), None);
    let unavailable = status.edges.pop().unwrap();
    assert_eq!(unavailable.signal, RadioSignal::TransmitPolicy(None));
}

#[cfg(target_os = "linux")]
#[test]
fn authoritative_unkey_requires_confirmed_fresh_inactive_input() {
    use crate::management::status::edges::RadioSignal;
    use rpt_advanced_core::controller::LocalReceiveRelease;
    let release = LocalReceiveRelease {
        duration_samples: 48,
        kerchunk: true,
    };

    for (conclusion, input, at_ms, expected) in [
        (Some(false), ReceiveTrace::Closed, 120, true),
        (None, ReceiveTrace::Closed, 120, false),
        (Some(false), ReceiveTrace::Closed, 601, false),
        (Some(false), ReceiveTrace::Other, 120, false),
    ] {
        let status = RadioStatus::default();
        let mut tracker = ReceiveReleaseTracker::default();
        status.receive_sample_ms.store(101, Ordering::Release);
        status.observe_qualified(Some(true), 100);
        tracker.observe(&status, 1, 100, ReceiveTrace::Admitted(1), None);
        assert!(status.edges.pop().is_some());
        tracker.observe(&status, 1, at_ms, input, Some(release));
        assert!(status.edges.pop().is_none());
        status.observe_qualified(conclusion, 120);
        assert!(status.edges.pop().is_some());
        tracker.observe(&status, 1, at_ms, ReceiveTrace::Other, None);
        assert_eq!(
            status.edges.pop().map(|edge| (edge.at_ms, edge.signal)),
            expected.then_some((at_ms, RadioSignal::ReceiveRelease(release)))
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_second_pending_receive_release_marks_the_old_observation_lost() {
    use crate::management::status::edges::RadioSignal;
    use rpt_advanced_core::controller::LocalReceiveRelease;

    let status = RadioStatus::default();
    let mut tracker = ReceiveReleaseTracker::default();
    status.receive_sample_ms.store(101, Ordering::Release);
    status.observe_qualified(Some(true), 100);
    assert!(status.edges.pop().is_some());
    let first = LocalReceiveRelease {
        duration_samples: 48,
        kerchunk: true,
    };
    let latest = LocalReceiveRelease {
        duration_samples: 960,
        kerchunk: false,
    };

    // The TX route can resume while the RX owner still reports the same physical burst.
    tracker.observe(&status, 1, 100, ReceiveTrace::Admitted(1), None);
    tracker.observe(&status, 1, 110, ReceiveTrace::Closed, Some(first));
    assert!(!status.edges.lost());
    tracker.observe(&status, 1, 111, ReceiveTrace::Admitted(1), None);
    tracker.observe(&status, 1, 112, ReceiveTrace::Closed, Some(latest));
    assert!(status.edges.lost());
    assert!(status.edges.pop().is_none());

    status.observe_qualified(Some(false), 113);
    assert!(status.edges.pop().is_some());
    tracker.observe(&status, 1, 113, ReceiveTrace::Other, None);
    let published = status.edges.pop().unwrap();
    assert_eq!(published.at_ms, 112);
    assert_eq!(published.signal, RadioSignal::ReceiveRelease(latest));
    assert!(status.edges.pop().is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn receive_burst_identifier_saturation_keeps_the_last_correlatable_release() {
    use crate::management::status::edges::RadioSignal;

    let status = RadioStatus::default();
    let maximum = u64::MAX >> 1;
    status.qualified_burst.store(maximum - 1, Ordering::Release);
    status.observe_qualified(Some(true), 100);
    assert_eq!(status.qualified_burst.load(Ordering::Acquire), maximum);
    status.observe_qualified(Some(false), 110);
    let last_release = status.qualified_end.load(Ordering::Acquire);
    assert_eq!(last_release >> 1, maximum);
    assert_eq!(last_release & 1, 1);
    while status.edges.pop().is_some() {}

    status.observe_qualified(Some(true), 120);
    assert_eq!(status.qualified_burst.load(Ordering::Acquire), u64::MAX);
    status.observe_qualified(Some(false), 130);
    assert_eq!(status.qualified_end.load(Ordering::Acquire), last_release);
    let signals = std::iter::from_fn(|| status.edges.pop())
        .map(|edge| edge.signal)
        .collect::<Vec<_>>();
    assert_eq!(
        signals,
        [
            RadioSignal::Receive {
                qualified: true,
                duration_ms: None,
            },
            RadioSignal::Receive {
                qualified: false,
                duration_ms: Some(10),
            },
        ],
    );
}

#[cfg(target_os = "linux")]
#[test]
fn transmit_release_waits_for_the_exact_receive_result_across_rekey() {
    use crate::management::status::edges::RadioSignal;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for conclusion in [Some(false), None] {
        let (mut runtime, owners) = audio_owners();
        let mut worker = worker();
        assert!(worker.attach(owners).is_ok());
        let status = &worker.receive.status;
        assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
        assert_eq!(tx(&worker, &mut [0.0; 8]), (0, 1));
        while status.edges.pop().is_some() {}

        // RX closes routing before it can finish observing the unkey. Let the
        // independent TX callback process the resulting controller transition.
        status.update_qualification(false, &worker.handoff);
        assert_eq!(tx(&worker, &mut [0.0; 8]).0, 0);
        while let Some(edge) = status.edges.pop() {
            assert!(!matches!(edge.signal, RadioSignal::ReceiveRelease(_)));
        }
        status.observe_qualified(conclusion, 0);
        // An immediately following valid key must not erase the prior result.
        assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
        assert_eq!(tx(&worker, &mut [0.0; 8]).0, 0);
        let releases = std::iter::from_fn(|| status.edges.pop())
            .filter_map(|edge| match edge.signal {
                RadioSignal::ReceiveRelease(value) => Some(value.duration_samples),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            releases,
            conclusion.map(|_| 8).into_iter().collect::<Vec<_>>()
        );

        drop(worker.stop());
        assert!(runtime.stop(1));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn stale_or_superseded_receive_release_cannot_describe_the_next_rf_burst() {
    use crate::management::status::edges::RadioSignal;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for superseded in [false, true] {
        let (mut runtime, owners) = audio_owners();
        let mut worker = worker();
        assert!(worker.attach(owners).is_ok());
        let status = &worker.receive.status;
        let releases = || {
            std::iter::from_fn(|| status.edges.pop())
                .filter_map(|edge| match edge.signal {
                    RadioSignal::ReceiveRelease(release) => Some(release.duration_samples),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        status.transmit_observation(100);
        assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
        assert_eq!(tx(&worker, &mut [0.0; 8]), (0, 1));
        // Split the RX handoff and its status publication, just as two independent
        // native callbacks can straddle this point in receive().
        status.update_qualification(false, &worker.handoff);
        assert_eq!(tx(&worker, &mut [0.0; 8]).0, 0);
        assert!(releases().is_empty());
        status.observe_qualified(Some(false), 100);
        if superseded {
            // A whole second RF burst ends before TX can consume the first receipt.
            assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
            assert_eq!(rx(&worker, false, &mut [0.0; 8]), 0);
        } else {
            // The management clock advances while no transmit callback arrives.
            status.transmit_observation(100 + crate::radio_feedback::FRESH_MS + 1);
        }
        assert_eq!(tx(&worker, &mut [0.0; 8]).0, 0);
        assert!(releases().is_empty());
        assert_eq!(status.edges.lost(), superseded);

        // A later, fully observed transmission still produces its own release.
        assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
        assert_eq!(tx(&worker, &mut [0.0; 8]), (0, 1));
        assert_eq!(rx(&worker, false, &mut [0.0; 8]), 0);
        assert_eq!(tx(&worker, &mut [0.0; 8]).0, 0);
        assert_eq!(releases(), [8]);
        assert!(!status.edges.lost());

        drop(worker.stop());
        assert!(runtime.stop(1));
    }
}

#[test]
fn remote_metadata_applies_non_fm_on_the_serial_transmit_owner() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners_with_config(
        8,
        &[(
            ResourceKind::TxSignaling,
            json!({"ptt":{"timing":{"hang_ms":0}}}),
        )],
    );
    let mut worker = worker();
    let context = std::ptr::from_ref(&*worker.transmit).cast_mut().cast();
    let mut linked = 99;
    assert_eq!(unsafe { metadata_callback(context, 0, &mut linked) }, 0);
    assert_eq!(linked, 0);
    assert_eq!(unsafe { metadata_callback(context, 32, &mut linked) }, -1);
    assert_eq!(
        unsafe { metadata_callback(std::ptr::null_mut(), 0, &mut linked) },
        -1
    );
    assert_eq!(
        unsafe { metadata_callback(context, 0, std::ptr::null_mut()) },
        -1
    );
    assert!(worker.attach(owners).is_ok());
    for (flags, expected_keyed) in [(9, 0), (25, 0), (0, 1)] {
        assert_eq!(unsafe { metadata_callback(context, flags, &mut linked) }, 0);
        for _ in 0..64 {
            assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
            assert_eq!(tx(&worker, &mut [0.0; 8]), (0, expected_keyed));
            assert_eq!(
                worker.transmit.status.remote_command_source_active(),
                flags != 25
            );
        }
        assert_eq!(unsafe { metadata_callback(context, flags, &mut linked) }, 0);
        assert_eq!(linked, 0);
    }
    drop(worker.stop());
    assert!(runtime.stop(0));
}

#[test]
fn local_ring_captures_squelch_delay_before_any_callback() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let services = unsafe { HostServices::open(crate::fixture::host_descriptor()) }.unwrap();
    for (delay, reserve) in [(0, 0), (150, 7200)] {
        let worker = RadioWorker::prepare(
            station::radio(services, 4096),
            Instant::now(),
            RadioStatus::default(),
            delay,
            50,
        )
        .unwrap_or_else(|_| panic!("prepare local ring"));
        let observation = worker.observer.observe().unwrap();
        assert_eq!(observation.capacity_samples, 14400);
        assert_eq!(observation.reserve_samples, reserve);
        assert_eq!(observation.target_samples, reserve);
        drop(worker.stop());
    }
}
fn rx(worker: &RadioWorker, receiving: bool, samples: &mut [f32]) -> i32 {
    unsafe {
        receive_callback(
            std::ptr::from_ref(&*worker.receive).cast_mut().cast(),
            &crate::fixture::receive_metadata(
                receiving,
                (*worker.receive.state.get()).elapsed_samples,
                samples.len() as u32,
            )
            .v1,
            samples.as_mut_ptr(),
            samples.len() as u32,
        )
    }
}
fn tx_with_ctcss(worker: &RadioWorker, samples: &mut [f32]) -> (i32, u32, u32) {
    let mut keyed = 99;
    let mut ctcss_enabled = 99;
    let result = unsafe {
        transmit_callback(
            std::ptr::from_ref(&*worker.transmit).cast_mut().cast(),
            samples.as_mut_ptr(),
            samples.len() as u32,
            &mut keyed,
            &mut ctcss_enabled,
        )
    };
    (result, keyed, ctcss_enabled)
}
fn tx(worker: &RadioWorker, samples: &mut [f32]) -> (i32, u32) {
    let (result, keyed, _) = tx_with_ctcss(worker, samples);
    (result, keyed)
}
#[test]
fn independent_callbacks_queue_processed_pcm_and_return_transmit_keying() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    // Exercise persistent conversion at callback cadence without creating backlog.
    for _ in 0..256 {
        assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
        let mut discard = [0.0; 8];
        assert_eq!(tx_with_ctcss(&worker, &mut discard), (0, 1, 1));
    }
    assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
    let mut samples = [9.0; 4];
    assert_eq!(tx(&worker, &mut samples), (0, 1));
    assert!(samples.iter().all(|sample| (*sample - 0.25).abs() < 0.0001));
    let mut samples = [9.0; 8];
    assert_eq!(tx(&worker, &mut samples), (0, 1));
    assert!(
        samples[..4]
            .iter()
            .all(|sample| (*sample - 0.25).abs() < 0.0001)
    );
    assert!(
        samples[4..]
            .iter()
            .all(|sample| sample.is_finite() && sample.abs() <= 1.0)
    );
    let owners = worker.stop().unwrap();
    assert!(
        runtime
            .node(station::LOCAL)
            .unwrap()
            .register_audio()
            .is_none()
    );
    drop(owners);
    assert!(runtime.stop(0));
}

#[test]
fn direct_transmit_callback_returns_activity_scoped_ctcss_separately_from_ptt() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners_with_config(
        8,
        &[(
            ResourceKind::TxSignaling,
            json!({
                "ptt":{"timing":{"hang_ms":100}},
                "ctcss":{"enabled":true,"on_input":true,"frequency_hz":100,"timing":{"hang_ms":20}}
            }),
        )],
    );
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());

    let mut output = [0.0; 8];
    assert_eq!(tx_with_ctcss(&worker, &mut output), (0, 0, 0));
    assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
    assert_eq!(tx_with_ctcss(&worker, &mut output), (0, 1, 1));

    drop(worker.stop());
    assert!(runtime.stop(0));
}
#[test]
fn absent_owners_and_invalid_sizes_fail_silent_and_unkeyed() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut worker = worker();
    for count in [0, 1, 8, 9] {
        let mut samples = vec![0.25; count];
        let expected = if count == 0 || count > 8 { -1 } else { 0 };
        assert_eq!(rx(&worker, true, &mut samples), expected);
        assert!(samples.iter().all(|s| *s == 0.0));
        samples.fill(0.25);
        assert_eq!(tx(&worker, &mut samples), (expected, 0));
        assert!(samples.iter().all(|s| *s == 0.0));
    }
    let (mut runtime, owners) = audio_owners();
    assert!(worker.attach(owners).is_ok());
    for count in [0, 9] {
        let mut samples = vec![0.25; count];
        assert_eq!(rx(&worker, true, &mut samples), -1);
        assert_eq!(tx(&worker, &mut samples), (-1, 0));
        assert!(samples.iter().all(|s| *s == 0.0));
    }
    runtime.stop(0);
    let mut samples = [0.25; 8];
    assert_eq!(rx(&worker, true, &mut samples), 0);
    assert!(
        worker.receive.status.snapshot().0,
        "gated generation must retain physical COS"
    );
    let qualified_token = worker.handoff.token.load(Ordering::Acquire);
    assert_eq!(qualified_token & 1, 1);
    assert_eq!(samples, [0.0; 8]);
    assert_eq!(rx(&worker, false, &mut samples), 0);
    assert!(!worker.receive.status.snapshot().0);
    assert_eq!(
        worker.handoff.token.load(Ordering::Acquire),
        qualified_token + 1,
        "gated unkey must close the old ring tail and request its reset"
    );
    samples.fill(0.25);
    assert_eq!(tx(&worker, &mut samples), (0, 0));
    assert_eq!(samples, [0.0; 8]);
    drop(worker.stop().unwrap());
    assert!(runtime.stop(0));
}

#[test]
fn malformed_callback_pointers_fail_without_publishing_audio_or_keying() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let worker = worker();
    let null = std::ptr::null_mut();
    let receive = std::ptr::from_ref(&*worker.receive).cast_mut().cast();
    let transmit = std::ptr::from_ref(&*worker.transmit).cast_mut().cast();
    let mut output = [0.25; 8];
    let mut keyed = 99;
    let mut ctcss_enabled = 99;
    unsafe {
        feedback_callback(std::ptr::null_mut(), std::ptr::null());
        assert_eq!(
            receive_callback(
                receive,
                &crate::fixture::receive_metadata(true, 0, 8).v1,
                null,
                8
            ),
            -1
        );
        assert_eq!(
            receive_callback(
                null.cast(),
                &crate::fixture::receive_metadata(true, 0, 8).v1,
                output.as_mut_ptr(),
                8
            ),
            -1
        );
        assert_eq!(output, [0.0; 8]);
        assert_eq!(
            transmit_callback(transmit, null, 8, &mut keyed, &mut ctcss_enabled),
            -1
        );
        keyed = 99;
        assert_eq!(
            transmit_callback(transmit, null, 8, &mut keyed, null.cast()),
            -1
        );
        assert_eq!(keyed, 0);
        assert_eq!(
            transmit_callback(transmit, null, 8, null.cast(), &mut ctcss_enabled),
            -1
        );
        assert_eq!(keyed, 0);
        assert_eq!(ctcss_enabled, 0);
        output.fill(0.25);
        keyed = 99;
        ctcss_enabled = 99;
        assert_eq!(
            transmit_callback(
                null.cast(),
                output.as_mut_ptr(),
                8,
                &mut keyed,
                &mut ctcss_enabled,
            ),
            -1
        );
        assert_eq!((output, keyed, ctcss_enabled), ([0.0; 8], 0, 0));
        output.fill(0.25);
        assert_eq!(
            transmit_callback(
                transmit,
                output.as_mut_ptr(),
                8,
                null.cast(),
                &mut ctcss_enabled,
            ),
            -1
        );
        assert_eq!(output, [0.0; 8]);
        output.fill(0.25);
        assert_eq!(
            transmit_callback(transmit, output.as_mut_ptr(), 8, &mut keyed, null.cast()),
            -1
        );
        assert_eq!(output, [0.0; 8]);
    }
    assert_eq!(
        worker
            .transmit
            .status
            .physical_feedback
            .load(Ordering::Acquire),
        0
    );
}

#[test]
fn duplicate_attachment_preserves_both_owner_pairs_and_adapter_errors_fail_silent() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners_with_maximum(4);
    let (mut other_runtime, other_owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    let returned = worker.attach(other_owners).expect_err("already attached");
    assert!(
        other_runtime
            .node(station::LOCAL)
            .unwrap()
            .register_audio()
            .is_none()
    );
    drop(returned);
    assert!(other_runtime.stop(0));
    let mut output = [0.25; 8];
    assert_eq!(tx(&worker, &mut output), (-1, 0));
    assert_eq!(output, [0.0; 8]);
    drop(worker.stop());
    assert!(runtime.stop(0));
}

#[test]
fn provider_failures_remain_silent_and_observable_without_losing_control() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    let (producer, consumer) = crate::link::ring::tests::failed_endpoints();
    worker.observer = producer.observer();
    worker.receive.state.get_mut().ring.current.producer = producer;
    worker.transmit.ring.get_mut().current.consumer = consumer;
    assert!(worker.attach(owners).is_ok());
    assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
    let mut output = [0.25; 8];
    assert_eq!(tx(&worker, &mut output), (0, 0));
    assert_eq!(output, [0.0; 8]);
    assert_eq!(
        worker
            .receive
            .status
            .handoff
            .write_failed_samples
            .load(Ordering::Relaxed),
        8
    );
    assert_eq!(
        worker
            .receive
            .status
            .handoff
            .render_failures
            .load(Ordering::Relaxed),
        1
    );
    let status = worker.local_status_text();
    assert!(status.starts_with("  local-rx: observation failed"));
    assert!(status.contains("local-rx-audio: awaiting first snapshot"));
    worker.report_faults("1000", 5_000);
    assert_eq!(worker.reported_faults, [0; 6]);
    let (producer, _) = InboundRing::open(48000, InboundPolicy::Peer).unwrap();
    worker.observer = producer.observer();
    worker.report_faults("1000\0", 10_000);
    assert_eq!(worker.reported_faults[3], 8);
    assert_eq!(worker.reported_faults[5], 1);
    drop(worker.stop());
    assert!(runtime.stop(0));
}
#[test]
fn physical_receive_route_failure_returns_the_unactivated_reservation() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let services = unsafe { HostServices::open(crate::fixture::host_descriptor()) }.unwrap();
    let before = crate::fixture::RADIO_DROPS.load(Ordering::Relaxed);
    let radio = station::radio(services, 8);
    assert!(radio.has_physical_input());
    RadioWorker::fail_next_for_test(TestFailure::InputRoute);
    let Err(PrepareFailure::Reservation(Error::Allocation, reservation)) =
        RadioWorker::prepare(radio, Instant::now(), RadioStatus::default(), 0, 50)
    else {
        panic!("expected physical receive route reservation failure");
    };
    assert_eq!(crate::fixture::RADIO_DROPS.load(Ordering::Relaxed), before);
    drop(reservation);
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(Ordering::Relaxed),
        before + 1
    );
}

#[test]
fn prepare_failure_returns_reservation_and_quiesce_destroys_before_owner_release() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let services = unsafe { HostServices::open(crate::fixture::host_descriptor()) }.unwrap();
    let before = crate::fixture::RADIO_DROPS.load(Ordering::Relaxed);
    RadioWorker::fail_next_for_test(TestFailure::Prepare);
    let Err(failure) = RadioWorker::prepare(
        station::radio(services, 8),
        Instant::now(),
        RadioStatus::default(),
        0,
        50,
    ) else {
        panic!("expected failure")
    };
    assert!(format!("{failure:?}").starts_with("Reservation("));
    let PrepareFailure::Reservation(_, radio) = failure else {
        panic!("unactivated reservation")
    };
    assert_eq!(crate::fixture::RADIO_DROPS.load(Ordering::Relaxed), before);
    drop(radio);
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    let owners = worker.stop().unwrap();
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(Ordering::Relaxed),
        before + 2
    );
    assert!(
        runtime
            .node(station::LOCAL)
            .unwrap()
            .register_audio()
            .is_none()
    );
    drop(owners);
    assert!(runtime.stop(0));
}

#[test]
fn radio_retirement_poll_preserves_callbacks_and_owners_while_pending() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    thread_local! { static PENDING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
    unsafe extern "C" fn quiesce(_: *mut c_void, _: *mut c_void) -> i32 {
        let remaining = PENDING.get();
        PENDING.set(remaining.saturating_sub(1));
        i32::from(remaining != 0)
    }
    let mut table = unsafe { crate::fixture::host_descriptor().read() };
    table.radio_quiesce = Some(quiesce);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let (mut runtime, owners) = audio_owners();
    let mut worker = RadioWorker::prepare(
        station::radio(services, 8),
        Instant::now(),
        RadioStatus::default(),
        0,
        50,
    )
    .unwrap_or_else(|_| panic!("prepare"));
    assert!(worker.attach(owners).is_ok());
    let before = crate::fixture::RADIO_DROPS.load(Ordering::Relaxed);
    PENDING.set(1);
    assert_eq!(worker.poll_stop(), Ok(false));
    assert!(worker.radio.is_some());
    assert_eq!(crate::fixture::RADIO_DROPS.load(Ordering::Relaxed), before);
    assert_eq!(worker.poll_stop(), Ok(true));
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(Ordering::Relaxed),
        before + 1
    );
    drop(worker.stop());
    let worker = RadioWorker::prepare(
        station::radio(services, 8),
        Instant::now(),
        RadioStatus::default(),
        0,
        50,
    )
    .unwrap_or_else(|_| panic!("prepare synchronous retirement"));
    PENDING.set(2);
    drop(worker.stop());
    assert_eq!(PENDING.get(), 0);
    assert!(runtime.stop(0));
}

#[test]
fn metadata_bind_failure_returns_the_unactivated_radio_reservation() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    unsafe extern "C" fn reject(
        _: *mut c_void,
        _: *mut c_void,
        _: crate::abi::rptadv_radio_metadata_v1,
    ) -> i32 {
        -42
    }
    // SAFETY: the fixture supplies a complete immutable host table.
    let mut table = unsafe { crate::fixture::host_descriptor().read() };
    table.radio_metadata_bind = Some(reject);
    // SAFETY: the leaked table remains live for the reservation's lifetime.
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let before = crate::fixture::RADIO_DROPS.load(Ordering::Relaxed);
    let failure = RadioWorker::prepare(
        station::radio(services, 8),
        Instant::now(),
        RadioStatus::default(),
        0,
        50,
    )
    .err()
    .expect("metadata binding must fail before activation");
    assert!(format!("{failure:?}").starts_with("Reservation(Operation)"));
    assert_eq!(crate::fixture::RADIO_DROPS.load(Ordering::Relaxed), before);
    drop(failure);
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(Ordering::Relaxed),
        before + 1
    );
}
#[test]
fn radio_status_preserves_the_original_edge_time() {
    let status = RadioStatus::default();
    assert_eq!(status.snapshot(), (false, 0));
    status.update(true, 2);
    status.update(true, 3);
    assert_eq!(status.snapshot(), (true, 2));
    status.update(false, u64::MAX);
    assert_eq!(status.snapshot(), (false, u64::MAX >> 1));
}

#[test]
fn meter_snapshots_follow_elapsed_samples_and_round_to_callback_end() {
    let mut meter = MeterWindow::new(50, 1_000);
    assert!(meter.observe(&[0.5; 960]).is_none());
    assert!(meter.observe(&[0.5; 960]).is_none());
    let snapshot = meter.observe(&[1.0; 960]).unwrap();
    assert_eq!(snapshot.timestamp_ms, 1_060);
    assert_eq!(snapshot.samples, 2_880);
    assert_eq!(snapshot.peak, 1.0);
    assert_eq!(snapshot.clipped_samples, 960);
    assert!((snapshot.rms - 0.5_f32.sqrt()).abs() < 0.0001);

    assert!(meter.observe(&[0.25; 960]).is_none());
    let next = meter.observe(&[0.25; 960]).unwrap();
    assert_eq!(next.timestamp_ms, 1_100);
    assert_eq!(next.samples, 1_920);
    assert_eq!(next.peak, 0.25);
    assert_eq!(next.clipped_samples, 0);
}

#[test]
fn meter_ignores_empty_calls_sanitizes_nonfinite_samples_and_saturates_deadlines() {
    let mut meter = MeterWindow::new(1, 0);
    meter.next_snapshot_sample = 2;
    assert!(meter.observe(&[]).is_none());
    assert!(meter.observe(&[f32::NAN]).is_none());
    let snapshot = meter.observe(&[1.0]).unwrap();
    assert_eq!(snapshot.samples, 2);
    assert_eq!(snapshot.peak, 1.0);
    assert_eq!(snapshot.clipped_samples, 1);
    assert!((snapshot.rms - 0.5_f32.sqrt()).abs() < 0.0001);

    let mut saturated = MeterWindow::new(1, u64::MAX);
    saturated.elapsed_samples = u64::MAX - 1;
    saturated.next_snapshot_sample = u64::MAX;
    saturated.samples = u64::MAX - 1;
    assert!(saturated.observe(&[0.0]).is_some());
    assert_eq!(saturated.next_snapshot_sample, u64::MAX);
}

#[test]
fn meter_status_formats_linear_levels_as_dbfs_and_silence_as_negative_infinity() {
    let active = RadioWorker::format_meter(
        "tx",
        Some(MeterSnapshot {
            peak: 0.5,
            rms: 0.25,
            ..MeterSnapshot::default()
        }),
    );
    assert!(active.contains("peak=-6.0dBFS rms=-12.0dBFS"));

    let silence = RadioWorker::format_meter(
        "tx",
        Some(MeterSnapshot {
            peak: 0.0,
            rms: 0.0,
            ..MeterSnapshot::default()
        }),
    );
    assert!(silence.contains("peak=-inf dBFS") || silence.contains("peak=-infdBFS"));
}

#[test]
fn callback_meter_snapshots_are_bounded_and_control_keeps_latest() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut worker = worker_with_interval(RadioStatus::default(), 1);
    let mut receive = [0.5; 8];
    let mut transmit = [0.5; 8];
    for _ in 0..6 {
        for _ in 0..6 {
            assert_eq!(rx(&worker, false, &mut receive), 0);
            assert_eq!(tx(&worker, &mut transmit).0, 0);
        }
    }
    worker.collect_snapshots();
    assert!(worker.local_status_text().contains("local-rx-audio: at="));
    assert!(worker.local_status_text().contains("transmit-audio: at="));
    assert!(
        worker
            .local_status_text()
            .contains("local-rx-ring-snapshot: occupancy=")
    );

    for _ in 0..6 {
        assert_eq!(rx(&worker, false, &mut receive), 0);
        assert_eq!(tx(&worker, &mut transmit).0, 0);
    }
    worker.collect_snapshots();
    let status = worker.local_status_text();
    assert!(status.contains("local-rx-audio: at="));
    assert!(status.contains("transmit-audio: at="));
    assert!(status.contains("dropped-snapshots=2"));
    drop(worker.stop());
}

#[test]
fn local_status_taps_measure_before_and_after_the_receive_gate() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    for _ in 0..8 {
        for _ in 0..300 {
            assert_eq!(rx(&worker, false, &mut [0.25; 8]), 0);
            assert_eq!(tx(&worker, &mut [0.0; 8]).0, 0);
        }
        worker.collect_snapshots();
    }
    let [
        provider,
        gated,
        ring,
        programme,
        voice,
        telemetry,
        station,
        telemetry_input,
        incoming_text,
        regeneration,
        link_mix,
    ] = worker.status_meters();
    assert!(incoming_text.is_none());
    assert!(regeneration.is_none());
    assert!((provider.unwrap().peak_dbfs.unwrap() + 12.0412).abs() < 0.001);
    for meter in [
        gated,
        ring,
        programme,
        voice,
        telemetry,
        station,
        telemetry_input,
        link_mix,
    ] {
        let meter = meter.unwrap();
        assert_eq!(meter.quality, crate::status_meter::Quality::Valid);
        assert_eq!(
            meter.signal_state,
            crate::status_meter::SignalState::Silence
        );
        assert_eq!(meter.valid_samples, 19_200);
    }
    drop(worker.stop());
    assert!(runtime.stop(0));
}

#[test]
fn reload_applies_snapshot_interval_at_each_callback_boundary() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    for _ in 0..6 {
        assert_eq!(rx(&worker, false, &mut [0.0; 8]), 0);
        assert_eq!(tx(&worker, &mut [0.0; 8]).0, 0);
    }
    configure_audio(
        &mut runtime,
        8,
        &[(
            ResourceKind::Radio,
            json!({
                "duplex_mode":"full","timing":{"status_snapshot_interval_ms":1}
            }),
        )],
        1,
    );
    for _ in 0..6 {
        assert_eq!(rx(&worker, false, &mut [0.0; 8]), 0);
        assert_eq!(tx(&worker, &mut [0.0; 8]).0, 0);
    }
    assert_eq!(worker.latest_receive_source_signals(), None);
    worker.collect_snapshots();
    assert_eq!(worker.latest_receive.map(|value| value.samples), Some(48));
    let signals = worker.latest_receive_source_signals().unwrap();
    assert_eq!(signals.source.stream, 1);
    // Six blocks before reload and six after it put the last eight-frame block at 88.
    assert_eq!(signals.source.sample, 88);
    assert_eq!(signals.frames, 8);
    assert_eq!(signals.levels.cos, Some(false));
    assert_eq!(worker.latest_transmit.map(|value| value.samples), Some(48));
    drop(worker.stop());
    assert!(runtime.stop(2));
}

#[test]
fn reload_local_ring_waits_for_both_owners_and_discards_previous_audio() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for receive_first in [true, false] {
        let (mut runtime, owners) = audio_owners();
        let mut worker = worker();
        assert!(worker.attach(owners).is_ok());
        for _ in 0..256 {
            assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
        }
        let original = worker.observer.clone();
        let generation = configure_audio(
            &mut runtime,
            8,
            &[(
                ResourceKind::RxSignaling,
                json!({
                    "timing":{"squelch_delay_ms":20}
                }),
            )],
            1,
        );
        let mut input = [0.5; 8];
        assert_eq!(rx(&worker, true, &mut input), 0);
        assert_eq!(input, [0.0; 8], "RX must wait for the matching local ring");
        let mut output = [9.0; 8];
        assert_eq!(tx_with_ctcss(&worker, &mut output), (0, 0, 0));
        assert_eq!(
            output, [0.0; 8],
            "awaiting a new ring must not replay old audio"
        );
        assert!(
            worker
                .update_local_ring(generation, LocalRingUpdate::prepare(20).unwrap())
                .is_none()
        );
        assert!(
            worker
                .update_local_ring(generation, LocalRingUpdate::prepare(30).unwrap())
                .is_some()
        );
        if receive_first {
            assert_eq!(rx(&worker, true, &mut [0.5; 8]), 0);
        } else {
            assert_eq!(tx(&worker, &mut output), (0, 0));
        }
        assert!(!worker.local_ring_applied(generation));
        assert!(worker.observer.same_generation(&original));
        if receive_first {
            assert_eq!(tx(&worker, &mut output).0, 0);
        } else {
            assert_eq!(rx(&worker, true, &mut [0.5; 8]), 0);
        }
        assert!(worker.local_ring_applied(generation));
        assert!(worker.local_ring_applied(generation));
        assert!(!worker.observer.same_generation(&original));
        assert_eq!(worker.observer.observe().unwrap().reserve_samples, 960);
        assert_eq!(
            output, [0.0; 8],
            "the new ring must exclude the retired burst"
        );
        assert!(
            worker.receive.status.snapshot().0,
            "ring adoption must retain physical carrier"
        );
        drop(worker.stop());
        assert!(runtime.stop(2));
    }
}

#[test]
fn local_ring_update_retries_when_either_endpoint_queue_is_full() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for receive_full in [true, false] {
        let mut worker = worker();
        let queued = LocalRingUpdate::prepare(20).unwrap();
        if receive_full {
            assert!(
                worker
                    .receive_updates
                    .ready
                    .push((2, queued.receive))
                    .is_ok()
            );
        } else {
            assert!(
                worker
                    .transmit_updates
                    .ready
                    .push((2, queued.transmit))
                    .is_ok()
            );
        }
        assert!(
            worker
                .update_local_ring(2, LocalRingUpdate::prepare(20).unwrap())
                .is_some()
        );
        assert!(worker.pending_update.is_none());
        drop(worker.stop());
    }
}

#[test]
fn replacement_endpoints_are_never_destroyed_during_callback_adoption() {
    struct Resource(Arc<AtomicU64>);
    impl Drop for Resource {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let drops = Arc::new(AtomicU64::new(0));
    let (mut owner, mut control) = EndpointOwner::new(Resource(drops.clone()));
    assert!(control.ready.push((2, Resource(drops.clone()))).is_ok());
    owner.adopt(1);
    assert_eq!(control.adopted.load(Ordering::Acquire), 0);
    owner.adopt(2);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    // Even a full return queue retains the next candidate until control drains it.
    assert!(control.ready.push((3, Resource(drops.clone()))).is_ok());
    owner.adopt(3);
    assert_eq!(control.adopted.load(Ordering::Acquire), 2);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    control.reclaim();
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    owner.adopt(3);
    assert_eq!(control.adopted.load(Ordering::Acquire), 3);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    control.reclaim();
    assert_eq!(drops.load(Ordering::Relaxed), 2);
    drop(owner);
    assert_eq!(drops.load(Ordering::Relaxed), 3);
}

#[test]
fn rapid_rekey_cannot_replay_previous_burst() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    for _ in 0..256 {
        assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
        assert_eq!(tx(&worker, &mut [0.0; 8]), (0, 1));
    }
    for _ in 0..4 {
        assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
    }
    assert_eq!(rx(&worker, false, &mut [0.0; 8]), 0);
    assert_eq!(rx(&worker, true, &mut [0.0; 8]), 0);
    assert!(
        worker
            .local_status_text()
            .contains("pending-reset-dropped=8")
    );
    let mut output = [9.0; 8];
    assert_eq!(tx(&worker, &mut output).0, 0);
    assert_eq!(
        output, [0.0; 8],
        "previous burst must not survive rapid rekey"
    );
    drop(worker.stop());
    assert!(runtime.stop(0));
}

#[test]
fn reset_failure_holds_acknowledgement_and_retries_without_old_audio() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
    assert_eq!(rx(&worker, false, &mut [0.0; 8]), 0);
    assert_eq!(rx(&worker, true, &mut [0.5; 8]), 0);
    RadioWorker::fail_next_for_test(TestFailure::Reset);
    let mut output = [9.0; 8];
    assert_eq!(tx(&worker, &mut output).0, 0);
    assert_eq!(output, [0.0; 8]);
    assert_eq!(
        worker
            .receive
            .status
            .handoff
            .reset_ack
            .load(Ordering::Acquire),
        0
    );
    assert!(worker.local_status_text().contains("reset-failures=1"));
    assert_eq!(rx(&worker, true, &mut [0.5; 8]), 0);
    assert!(
        worker
            .local_status_text()
            .contains("pending-reset-dropped=16")
    );
    assert_eq!(tx(&worker, &mut output).0, 0);
    assert_eq!(output, [0.0; 8]);
    assert_eq!(
        worker
            .receive
            .status
            .handoff
            .reset_ack
            .load(Ordering::Acquire),
        2
    );
    for _ in 0..256 {
        assert_eq!(rx(&worker, true, &mut [0.5; 8]), 0);
        assert_eq!(tx(&worker, &mut output).0, 0);
    }
    assert!(output.iter().all(|sample| (*sample - 0.5).abs() < 0.0001));
    worker.report_faults("1000", 4_999);
    assert_eq!(worker.reported_faults, [0; 6]);
    worker.report_faults("1000", 5_000);
    assert_eq!(worker.reported_faults[2], 16);
    assert_eq!(worker.reported_faults[4], 1);
    worker.report_faults("1000", 10_000);
    assert_eq!(worker.last_report_ms, 10_000);
    drop(worker.stop());
    assert!(runtime.stop(0));
}

#[test]
fn idle_transmit_does_not_consume_or_conceal_and_new_prefix_is_retained() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    for _ in 0..3 {
        // All edges fit within one elapsed millisecond and precede a TX callback.
        assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
        assert_eq!(rx(&worker, false, &mut [0.0; 8]), 0);
    }
    assert_eq!(tx(&worker, &mut [9.0; 8]).0, 0);
    assert_eq!(
        worker
            .receive
            .status
            .handoff
            .reset_ack
            .load(Ordering::Acquire),
        6
    );
    let before = worker.observer.observe().unwrap();
    for _ in 0..256 {
        assert_eq!(tx(&worker, &mut [9.0; 8]).0, 0);
    }
    let after = worker.observer.observe().unwrap();
    assert_eq!(after.missing_samples, before.missing_samples);
    assert_eq!(after.available_samples, 0);
    assert_eq!(rx(&worker, true, &mut [0.5; 8]), 0);
    assert_eq!(worker.observer.observe().unwrap().available_samples, 8);
    let mut output = [0.0; 8];
    for _ in 0..256 {
        assert_eq!(tx(&worker, &mut output).0, 0);
        assert_eq!(rx(&worker, true, &mut [0.5; 8]), 0);
    }
    assert!(output.iter().all(|sample| (*sample - 0.5).abs() < 0.0001));
    assert!(
        worker
            .local_status_text()
            .contains("pending-reset-dropped=16")
    );
    drop(worker.stop());
    assert!(runtime.stop(0));
}

#[test]
fn processing_panics_are_contained_and_silence_both_endpoints() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    RadioWorker::fail_next_for_test(TestFailure::ReceivePanic);
    let mut samples = [0.25; 8];
    assert_eq!(rx(&worker, true, &mut samples), -1);
    assert!(
        !worker.receive.status.snapshot().0,
        "processing failure must cancel the current receive admission"
    );
    assert_eq!(samples, [0.0; 8]);
    samples.fill(0.25);
    assert_eq!(rx(&worker, true, &mut samples), 0);
    RadioWorker::fail_next_for_test(TestFailure::TransmitPanic);
    assert_eq!(tx(&worker, &mut samples), (-1, 0));
    assert_eq!(samples, [0.0; 8]);
    drop(worker.stop());
    assert!(runtime.stop(0));
}

#[test]
fn receive_processing_mutes_qualified_dtmf_before_local_handoff() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    let mut final_output = [1.0; 8];
    for block in 0..400 {
        let mut samples = std::array::from_fn::<_, 8, _>(|i| {
            let time = (block * 8 + i) as f32 / 48000.0;
            0.25 * ((std::f32::consts::TAU * 697.0 * time).sin()
                + (std::f32::consts::TAU * 1209.0 * time).sin())
        });
        assert_eq!(rx(&worker, true, &mut samples), 0);
        assert_eq!(tx(&worker, &mut final_output), (0, 1));
    }
    assert_eq!(final_output, [0.0; 8]);
    drop(worker.stop().unwrap());
    assert!(runtime.stop(0));
}

#[test]
fn failed_host_activation_returns_reservation_without_consuming_owners() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners();
    let services = unsafe { HostServices::open(crate::fixture::host_descriptor()) }.unwrap();
    let before = crate::fixture::RADIO_DROPS.load(Ordering::Relaxed);
    crate::fixture::RADIO_ACTIVATE_RESULT.store(1, Ordering::Release);
    let Err(failure) = RadioWorker::prepare(
        station::radio(services, 8),
        Instant::now(),
        RadioStatus::default(),
        0,
        50,
    ) else {
        panic!("activation must fail")
    };
    assert!(format!("{failure:?}").starts_with("Activation("));
    let PrepareFailure::Activation(error, mut failed) = failure else {
        panic!("retain partial activation")
    };
    assert!(matches!(error, Error::Operation));
    assert_eq!(crate::fixture::RADIO_DROPS.load(Ordering::Relaxed), before);
    assert_eq!(failed.poll_stop(), Ok(true));
    drop(failed);
    let mut worker = RadioWorker::prepare(
        station::radio(services, 8),
        Instant::now(),
        RadioStatus::default(),
        0,
        50,
    )
    .unwrap_or_else(|_| panic!("reservation retry"));
    assert!(worker.attach(owners).is_ok());
    drop(worker.stop().unwrap());
    assert_eq!(
        crate::fixture::RADIO_DROPS.load(Ordering::Relaxed),
        before + 2
    );
    assert!(runtime.stop(0));
}

#[test]
fn activation_installs_both_inactive_endpoints_and_destroy_still_sees_live_owners() {
    use std::cell::Cell;
    struct Probe {
        receive: Cell<*mut c_void>,
        transmit: Cell<*mut c_void>,
        destroyed: Cell<bool>,
    }
    unsafe extern "C" fn activate(
        context: *mut c_void,
        _: *mut c_void,
        receive: crate::abi::rptadv_radio_receive_v3,
        receive_context: *mut c_void,
        transmit: crate::abi::rptadv_radio_transmit_v3,
        transmit_context: *mut c_void,
    ) -> i32 {
        let probe = unsafe { &*context.cast::<Probe>() };
        probe.receive.set(receive_context);
        probe.transmit.set(transmit_context);
        let mut samples = [0.25; 8];
        let mut keyed = 9;
        let mut ctcss_enabled = 9;
        assert_eq!(
            unsafe {
                receive.unwrap()(
                    receive_context,
                    &crate::fixture::receive_metadata(true, 0, 8).v1,
                    samples.as_mut_ptr(),
                    8,
                )
            },
            0
        );
        assert_eq!(
            unsafe {
                transmit.unwrap()(
                    transmit_context,
                    samples.as_mut_ptr(),
                    8,
                    &mut keyed,
                    &mut ctcss_enabled,
                )
            },
            0
        );
        assert_eq!(samples, [0.0; 8]);
        assert_eq!(keyed, 0);
        assert_eq!(ctcss_enabled, 0);
        0
    }
    unsafe extern "C" fn destroy(context: *mut c_void, radio: *mut c_void) {
        let probe = unsafe { &*context.cast::<Probe>() };
        let mut samples = [0.25; 8];
        let mut keyed = 0;
        let mut ctcss_enabled = 0;
        // Both owners remain callable during destruction. Feed real input
        // through the converter's intrinsic FIR startup before checking PCM.
        for _ in 0..64 {
            samples.fill(0.25);
            assert_eq!(
                unsafe {
                    receive_callback(
                        probe.receive.get(),
                        &crate::fixture::receive_metadata(
                            true,
                            (*(*probe.receive.get().cast::<ReceiveContext>()).state.get())
                                .elapsed_samples,
                            8,
                        )
                        .v1,
                        samples.as_mut_ptr(),
                        8,
                    )
                },
                0
            );
            assert_eq!(
                unsafe {
                    transmit_callback(
                        probe.transmit.get(),
                        samples.as_mut_ptr(),
                        8,
                        &mut keyed,
                        &mut ctcss_enabled,
                    )
                },
                0
            );
        }
        assert!(samples.iter().all(|sample| (*sample - 0.25).abs() < 0.001));
        assert_eq!(keyed, 1);
        assert_eq!(ctcss_enabled, 1);
        probe.destroyed.set(true);
        unsafe {
            (*crate::fixture::host_descriptor()).radio_destroy.unwrap()(
                std::ptr::null_mut(),
                radio,
            );
        }
    }
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let probe = Box::leak(Box::new(Probe {
        receive: Cell::new(std::ptr::null_mut()),
        transmit: Cell::new(std::ptr::null_mut()),
        destroyed: Cell::new(false),
    }));
    let mut table = unsafe { crate::fixture::host_descriptor().read() };
    table.context = std::ptr::from_mut(probe).cast();
    table.radio_activate = Some(activate);
    table.radio_destroy = Some(destroy);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let (mut runtime, owners) = audio_owners();
    let mut worker = RadioWorker::prepare(
        station::radio(services, 8),
        Instant::now(),
        RadioStatus::default(),
        0,
        50,
    )
    .unwrap_or_else(|_| panic!("prepare"));
    assert!(worker.attach(owners).is_ok());
    let owners = worker.stop().unwrap();
    assert!(probe.destroyed.get());
    assert!(
        runtime
            .node(station::LOCAL)
            .unwrap()
            .register_audio()
            .is_none()
    );
    drop(owners);
    assert!(runtime.stop(0));
}

#[test]
fn vad_pending_speech_retains_pcm_in_existing_delay_ring() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    let update = LocalRingUpdate::prepare(160).unwrap();
    worker.observer = update.transmit.observer.clone();
    worker.receive.state.get_mut().ring.current = update.receive;
    worker.transmit.ring.get_mut().current = update.transmit;
    let mut metadata = crate::fixture::receive_metadata(false, 0, 8);
    metadata.v1.raw_receiver_keyed = 1;
    metadata.v1.vad_mode = 1;
    metadata.v1.rf_burst_id = 1;
    metadata.v1.vad_preroll_frames = 7680;
    let mut samples = [0.25; 8];
    assert_eq!(
        unsafe {
            receive_callback(
                std::ptr::from_ref(&*worker.receive).cast_mut().cast(),
                &metadata.v1,
                samples.as_mut_ptr(),
                8,
            )
        },
        0
    );
    assert_eq!(
        worker.observer.observe().unwrap().available_samples,
        8,
        "pending VAD speech must retain the first syllable"
    );
    let mut output = [9.0; 8];
    assert_eq!(tx(&worker, &mut output), (0, 0));
    assert_eq!(output, [0.0; 8]);
    drop(worker.stop());
}

#[test]
fn source_failure_cancels_admission_without_requiring_pcm_or_identity() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    for _ in 0..64 {
        rx(&worker, true, &mut [0.25; 8]);
        tx(&worker, &mut [0.0; 8]);
    }
    let mut output = [0.0; 8];
    assert_eq!(tx(&worker, &mut output).1, 1);
    let mut cancellation = crate::fixture::receive_metadata(false, 0, 0);
    cancellation.v1.status = -1;
    cancellation.v1.generation_id = 0;
    assert_eq!(
        unsafe {
            receive_callback(
                std::ptr::from_ref(&*worker.receive).cast_mut().cast(),
                &cancellation.v1,
                std::ptr::null_mut(),
                0,
            )
        },
        0
    );
    assert_eq!(tx(&worker, &mut output), (0, 0));
    assert_eq!(output, [0.0; 8]);
    drop(worker.stop());
}

#[test]
fn same_generation_ring_replacement_requires_new_endpoint_acknowledgments() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners();
    let generation = runtime.status(0)[0].1.active.unwrap();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    for _ in 0..2 {
        assert!(
            worker
                .update_local_ring(generation, LocalRingUpdate::prepare(0).unwrap())
                .is_none()
        );
        assert!(
            !worker.local_ring_applied(generation),
            "previous adoption cannot acknowledge a new live policy update"
        );
        rx(&worker, true, &mut [0.25; 8]);
        assert!(!worker.local_ring_applied(generation));
        tx(&worker, &mut [0.0; 8]);
        assert!(worker.local_ring_applied(generation));
    }
    drop(worker.stop());
}

#[test]
fn vad_rapid_rekey_retains_first_pcm_without_waiting_for_transmit_reset() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    let update = LocalRingUpdate::prepare(160).unwrap();
    worker.observer = update.transmit.observer.clone();
    worker.receive.state.get_mut().ring.current = update.receive;
    worker.transmit.ring.get_mut().current = update.transmit;
    for (first, raw, burst) in [(0, true, 1), (8, false, 1), (16, true, 2)] {
        let mut metadata = crate::fixture::receive_metadata(false, first, 8);
        metadata.v1.raw_receiver_keyed = u32::from(raw);
        metadata.v1.vad_mode = 1;
        metadata.v1.rf_burst_id = burst;
        metadata.v1.vad_preroll_frames = 7680;
        assert_eq!(
            unsafe {
                receive_callback(
                    std::ptr::from_ref(&*worker.receive).cast_mut().cast(),
                    &metadata.v1,
                    [0.25; 8].as_mut_ptr(),
                    8,
                )
            },
            0
        );
    }
    assert_eq!(
        worker.observer.observe().unwrap().available_samples,
        24,
        "VAD must retain every new burst's onset even before TX runs"
    );
    drop(worker.stop());
}

#[path = "worker_vad_tests.rs"]
mod vad;

#[test]
fn registered_local_rf_delay_fences_queued_audio_and_key_before_tx_callback() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (mut runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    let port = station::LOCAL.parse().unwrap();
    let action = rpt_advanced_core::command_language::prepare_runtime_action(
        &serde_json::json!({"action":"rx_mute_toggle","target":"port"}),
    )
    .unwrap();
    let clock = RuntimeClock {
        now_ms: 10,
        wall_seconds: 0,
        wall_subsecond_ms: 0,
        civil: None,
    };
    let mut pcm = [0.; 8];
    for _ in 0..64 {
        assert_eq!(rx(&worker, true, &mut [0.625; 8]), 0);
    }
    runtime
        .management_action(port, "mgr", &action, clock)
        .unwrap();
    assert_eq!(rx(&worker, true, &mut [0.; 8]), 0);
    runtime
        .management_action(port, "mgr", &action, clock)
        .unwrap();
    for _ in 0..64 {
        assert_eq!(tx(&worker, &mut pcm), (0, 0));
        assert_eq!(pcm, [0.; 8]);
    }
    assert!((0..320).any(|_| {
        assert_eq!(rx(&worker, true, &mut [0.25; 8]), 0);
        tx(&worker, &mut pcm) == (0, 1) && pcm.iter().any(|v| *v > 0.1)
    }));
    drop(worker.stop());
    assert!(runtime.stop(30));
}

#[test]
fn native_source_levels_reject_invalid_qualifiers_independently() {
    let mut source = crate::fixture::receive_metadata(false, 0, 8);
    source.subaudible_active = 2;
    assert!(native_source_levels(&source).is_none());
    source.subaudible_active = 0;
    source.dcs_valid = 2;
    assert!(native_source_levels(&source).is_none());
    source.dcs_valid = 0;
    for index in [-2, 38] {
        source.ctcss_decode_index = index;
        assert!(native_source_levels(&source).is_none());
    }
    source.ctcss_decode_index = 37;
    assert_eq!(native_source_levels(&source).unwrap().ctcss, Some(true));
}

#[test]
fn worker_routes_same_source_native_cos_and_ctcss_without_granting_ptt() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (_runtime, owners) = audio_owners();
    let mut worker = worker();
    assert!(worker.attach(owners).is_ok());
    let mut pcm = [0.25; 8];
    let mut metadata = crate::fixture::receive_metadata(false, 123, 8);
    metadata.v1.generation_id = 43;
    metadata.carrier_active = 1;
    metadata.subaudible_active = 1;
    metadata.ctcss_decode_index = 17;
    assert_eq!(
        // SAFETY: fixture owns these serial callbacks and the exact native block.
        unsafe {
            receive_callback(
                std::ptr::from_ref(&*worker.receive).cast_mut().cast(),
                &metadata.v1,
                pcm.as_mut_ptr(),
                8,
            )
        },
        0
    );
    // SAFETY: controlled fixture has no competing callback.
    let observed = unsafe { &*worker.receive.state.get() }
        .source_signals
        .unwrap();
    assert_eq!(
        (
            observed.source.stream,
            observed.source.sample,
            observed.frames
        ),
        (43, 123, 8)
    );
    assert_eq!(
        (
            observed.levels.cos,
            observed.levels.ctcss,
            observed.levels.vad
        ),
        (Some(true), Some(true), None)
    );
    assert_eq!(observed.source.born_ns, None);
    assert_eq!(tx(&worker, &mut pcm), (0, 0));
}

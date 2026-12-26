use super::*;
use crate::media::SpeechStream;
use rpt_advanced_core::{
    link::{HumanMessage, TextAudience, TextOrigin},
    media::{Cancellation, SpeechRequest, SpeechSource},
};
use std::{
    ffi::{CStr, c_void},
    path::Path,
    ptr::NonNull,
    sync::Arc,
};

#[derive(Default)]
pub(crate) struct SpeechFixture {
    release: AtomicBool,
    pub(crate) opened: Mutex<Vec<String>>,
    active: AtomicUsize,
    maximum: AtomicUsize,
    fragment_sample: Option<fn(&str) -> f32>,
}

impl SpeechFixture {
    pub(crate) fn with_fragment_samples(sample: fn(&str) -> f32) -> Self {
        Self {
            fragment_sample: Some(sample),
            ..Self::default()
        }
    }
}
struct StreamFixture {
    state: Arc<SpeechFixture>,
    text: String,
    read: usize,
    format_pending: bool,
}

pub(crate) fn preparer(state: Arc<SpeechFixture>) -> NativeMediaPreparer {
    unsafe extern "C" fn open(
        context: *const c_void,
        request: *const super::super::ffi::rptadv_media_speech_request,
        _: *const super::super::ffi::rptadv_media_cancellation,
        output: *mut *mut c_void,
    ) -> i32 {
        let state = unsafe { &*context.cast::<Arc<SpeechFixture>>() }.clone();
        let request = unsafe { &*request };
        assert_eq!(request.speed_percent, 100);
        // Cached telemetry asks the provider for unscaled PCM. Linked text applies gain there.
        assert!(matches!(request.level_db, -6 | 0));
        assert_eq!(unsafe { CStr::from_ptr(request.model) }, c"voice.onnx");
        let text = unsafe { CStr::from_ptr(request.text) }
            .to_str()
            .unwrap()
            .to_owned();
        let active = state.active.fetch_add(1, Ordering::AcqRel) + 1;
        state.maximum.fetch_max(active, Ordering::AcqRel);
        // Observers waiting for this publication can now count the live stream.
        state.opened.lock().unwrap().push(text.clone());
        unsafe {
            *output = Box::into_raw(Box::new(StreamFixture {
                state,
                text,
                read: 0,
                format_pending: true,
            }))
            .cast();
        }
        0
    }
    unsafe extern "C" fn read(
        handle: *mut c_void,
        cancel: *const super::super::ffi::rptadv_media_cancellation,
        output: *mut f32,
        capacity: usize,
        event: *mut super::super::ffi::rptadv_media_step,
    ) -> i32 {
        let stream = unsafe { &mut *handle.cast::<StreamFixture>() };
        if std::mem::take(&mut stream.format_pending) {
            unsafe {
                *event = super::super::ffi::rptadv_media_step {
                    kind: 1,
                    sample_rate_hz: 48000,
                    samples: 0,
                };
            }
            return 0;
        }
        let body = stream
            .text
            .split_once(" says: ")
            .map_or(stream.text.as_str(), |(_, body)| body);
        if body.starts_with("F failure") {
            return -4;
        }
        let cancel = unsafe { &*cancel };
        // Deterministic external-source stall, released by the test or cancellation.
        if (body.starts_with('A') || body.starts_with('é'))
            && !stream.state.release.load(Ordering::Acquire)
        {
            if unsafe { cancel.is_cancelled.unwrap()(cancel.context) } != 0 {
                return -6;
            }
            unsafe {
                *event = super::super::ffi::rptadv_media_step {
                    kind: 0,
                    sample_rate_hz: 0,
                    samples: 0,
                };
            }
            return 0;
        }
        let frames = if body.starts_with("empty") {
            0
        } else if body.starts_with("large") {
            if stream.read < 20 { capacity } else { 0 }
        } else {
            usize::from(stream.read == 0)
        };
        let sample = match stream.state.fragment_sample {
            Some(sample) => sample(body),
            None if body.starts_with('B') => 0.5,
            None => 0.25,
        };
        unsafe {
            *event = super::super::ffi::rptadv_media_step {
                kind: if frames == 0 { 3 } else { 2 },
                sample_rate_hz: 0,
                samples: frames,
            };
            std::slice::from_raw_parts_mut(output, frames).fill(sample);
        }
        stream.read += 1;
        0
    }
    unsafe extern "C" fn close(handle: *mut c_void) {
        let stream = unsafe { Box::from_raw(handle.cast::<StreamFixture>()) };
        stream.state.active.fetch_sub(1, Ordering::AcqRel);
    }
    unsafe extern "C" fn destroy(handle: *mut c_void) {
        drop(unsafe { Box::from_raw(handle.cast::<Arc<SpeechFixture>>()) });
    }
    let mut preparer =
        NativeMediaPreparer::new(Path::new("unused"), Path::new("unused"), 30000).unwrap();
    preparer.speech = Arc::new(super::super::Context {
        pcm: Default::default(),
        handle: NonNull::new(Box::into_raw(Box::new(state)).cast()).unwrap(),
        destroy,
        step_stream: read,
        close_stream: close,
        open_file: None,
        fixture_prompts: false,
        open_speech: Some(open),
    });
    preparer
}

pub(crate) fn prompt_preparer(state: Arc<SpeechFixture>) -> NativeMediaPreparer {
    preparer(state).with_prompt_fixture()
}

fn message(peer: usize, body: String) -> HumanMessage {
    HumanMessage {
        origin: TextOrigin {
            station_generation: 1,
            connection_generation: peer as u64 + 1,
            peer: peer.to_string(),
            protocol: 1,
        },
        source: peer.to_string(),
        represented_source: None,
        audience: TextAudience::Broadcast,
        body: Arc::from(body),
    }
}
fn speech() -> SpeechSource {
    SpeechSource {
        text: String::new(),
        model: "voice.onnx".into(),
        speed_percent: 100,
        level_db: -6,
    }
}

#[test]
fn text_admission_counts_utf8_bytes_and_reserves_origin_and_node_quotas() {
    let mut executor = TextExecutor::fixture(1, preparer(Arc::default())).unwrap();
    executor.start().unwrap();
    // Keep consumers alive without rendering: admitted includes queued/active PCM.
    let mut readers = Vec::new();
    for peer in 0..17 {
        readers.push(
            executor
                .register("1000", message(peer, String::new()).origin)
                .unwrap(),
        );
    }
    assert!(
        executor
            .register("1000", message(0, String::new()).origin)
            .is_err()
    );
    assert!(
        executor
            .register("2000", message(99, String::new()).origin)
            .is_err()
    );
    assert_eq!(
        executor.admit(message(0, "é".repeat(2048)), speech()),
        Admission::Accepted
    );
    assert_eq!(
        executor.admit(message(0, "é".repeat(2048) + "x"), speech()),
        Admission::TooLarge
    );
    for _ in 0..3 {
        assert_eq!(
            executor.admit(message(0, "A waiting".into()), speech()),
            Admission::Accepted
        );
    }
    assert_eq!(
        executor.admit(message(0, "fifth".into()), speech()),
        Admission::OriginFull
    );
    for peer in 1..16 {
        for _ in 0..4 {
            assert_eq!(
                executor.admit(message(peer, "A waiting".into()), speech()),
                Admission::Accepted
            );
        }
    }
    assert_eq!(
        executor.admit(message(16, "full node".into()), speech()),
        Admission::NodeFull
    );
    executor.cancel(&message(0, String::new()).origin);
    executor.stop();
    assert_eq!(executor.start(), Err(MediaError::Cancelled));
    assert!(matches!(
        executor.register("1000", message(99, String::new()).origin),
        Err(MediaError::Cancelled)
    ));
    assert_eq!(
        executor.admit(message(16, "stopped".into()), speech()),
        Admission::Stopping
    );
    drop(readers);
}

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "bounded worker did not make progress"
        );
        thread::yield_now();
    }
}

#[test]
fn text_admission_fairness_keeps_same_origin_order_while_another_stalls() {
    let state = Arc::new(SpeechFixture::default());
    let mut executor = TextExecutor::fixture(1, preparer(Arc::clone(&state))).unwrap();
    let mut first = executor
        .register("1000", message(1, String::new()).origin)
        .unwrap();
    let mut second = executor
        .register("1000", message(2, String::new()).origin)
        .unwrap();
    for body in ["A first", "A second", "A third"] {
        assert_eq!(
            executor.admit(message(1, body.into()), speech()),
            Admission::Accepted
        );
    }
    until(|| state.opened.lock().unwrap().as_slice() == ["A first"]);
    assert_eq!(
        executor.admit(message(2, "B independent".into()), speech()),
        Admission::Accepted
    );
    let mut heard = Vec::new();
    until(|| {
        let mut output = [0.0; 32];
        if second.render(&mut output) {
            heard.extend(output.into_iter().filter(|v| *v != 0.0));
        }
        !heard.is_empty()
    });
    assert_eq!(heard, [0.5]);
    assert_eq!(state.maximum.load(Ordering::Acquire), 2);
    assert_eq!(
        state.opened.lock().unwrap().as_slice(),
        ["A first", "B independent"]
    );
    state.release.store(true, Ordering::Release);
    until(|| {
        first.render(&mut [0.0; 32]);
        second.render(&mut [0.0; 32]);
        state.opened.lock().unwrap().len() == 4
    });
    let opened = state.opened.lock().unwrap();
    assert_eq!(
        opened
            .iter()
            .filter(|s| s.starts_with('A'))
            .cloned()
            .collect::<Vec<_>>(),
        ["A first", "A second", "A third"]
    );
    drop(opened);
    executor.stop();
}

#[test]
fn text_admission_full_ring_obeys_process_budget_and_releases_quota_after_retirement() {
    let mut preparer = preparer(Arc::default());
    preparer.timeout_ms = 20;
    let mut executor = TextExecutor::fixture(1, preparer).unwrap();
    let mut reader = executor
        .register("1000", message(1, String::new()).origin)
        .unwrap();
    assert_eq!(
        executor.admit(message(1, "large stream".into()), speech()),
        Admission::Accepted
    );
    until(|| {
        let guard = reader.origin.ready.lock().unwrap();
        guard.slots() < 4
    });
    // Do not consume until the producer has exhausted its original full-ring budget.
    until(|| {
        if reader.current.is_none() {
            reader.current = reader.ready.pop().ok();
        }
        reader
            .current
            .as_ref()
            .is_some_and(|item| item.ticket.failed.load(Ordering::Acquire))
    });
    let mut output = [0.0; 16];
    assert!(!reader.render(&mut output));
    assert_eq!(output, [0.0; 16]);
    until(|| reader.origin.pending.load(Ordering::Acquire) == 0);
    assert_eq!(
        executor.admit(message(1, "B recovered".into()), speech()),
        Admission::Accepted
    );
    let mut observed = [0.0; 16];
    // Existing private progress audio in the sum must never enter the public tap.
    output.fill(0.25);
    until(|| reader.render_observed(&mut output, Some(&mut observed)));
    assert!(observed.iter().any(|sample| *sample != 0.0));
    for (sum, public) in output.into_iter().zip(observed) {
        assert_eq!(sum, 0.25 + public);
    }
    executor.cancel(reader.origin());
    assert!(!reader.render(&mut [0.0; 16]));
    executor.stop();
}

#[test]
fn text_lifecycle_ready_endpoint_does_not_retain_its_own_origin() {
    let mut executor = TextExecutor::fixture(1, preparer(Arc::default())).unwrap();
    let reader = executor
        .register("1000", message(1, String::new()).origin)
        .unwrap();
    let weak = Arc::downgrade(&reader.origin);
    assert_eq!(
        executor.admit(message(1, "B ready".into()), speech()),
        Admission::Accepted
    );
    until(|| reader.origin.ready.lock().unwrap().slots() < 4);
    executor.stop();
    drop(reader);
    drop(executor);
    assert!(
        weak.upgrade().is_none(),
        "ready PCM must not form an endpoint-owner cycle"
    );
}

#[test]
fn text_generation_fences_reject_wrong_origin_and_observe_only_metadata() {
    let mut executor = TextExecutor::fixture(1, preparer(Arc::default())).unwrap();
    let mut reader = executor
        .register("1000", message(1, String::new()).origin)
        .unwrap();
    assert_eq!(
        executor.admit(message(1, "B secret body never logged".into()), speech()),
        Admission::Accepted
    );
    until(|| {
        if reader.current.is_none() {
            reader.current = reader.ready.pop().ok();
        }
        reader.current.is_some()
    });
    reader.current.as_mut().unwrap().origin = Arc::new(message(2, String::new()).origin);
    assert!(!reader.render(&mut [0.0; 16]));
    assert_eq!(
        executor.admit(message(1, "B current generation".into()), speech()),
        Admission::Accepted
    );
    until(|| reader.render(&mut [0.0; 16]));
    executor.cancel(reader.origin());
    assert_eq!(
        executor.admit(message(1, "B retired".into()), speech()),
        Admission::Stopping
    );
    let observation = executor.observation();
    assert_eq!(observation.admitted, 2);
    assert_eq!(observation.rejected[3], 1);
    assert_eq!(observation.cancelled_origins, 1);
    executor.stop();
}

#[test]
fn text_reader_fences_stale_cancelled_delayed_empty_and_failed_segments() {
    for case in 0..5 {
        let mut executor = TextExecutor::fixture(1, preparer(Arc::default())).unwrap();
        let mut reader = executor
            .register("1000", message(1, String::new()).origin)
            .unwrap();
        assert_eq!(
            executor.admit(message(1, "B ready".into()), speech()),
            Admission::Accepted
        );
        until(|| {
            if reader.current.is_none() {
                reader.current = reader.ready.pop().ok();
            }
            reader.current.is_some()
        });
        let mut held_producer = None;
        let item = reader.current.as_mut().unwrap();
        let ticket = Arc::clone(&item.ticket);
        match case {
            0 => reader.completed_sequence = item.sequence,
            1 => reader.origin.cancel(),
            2 => item.delay += 1,
            3 => {
                let (producer, ring) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
                held_producer = Some(producer);
                item.reader.ring = ring;
                item.reader.progress.budget.store(1, Ordering::Release);
            }
            _ => item.reader.ring = crate::link::ring::tests::failed_sample_consumer(),
        }
        let mut output = [0.0; 16];
        assert!(!reader.render(&mut output), "case={case}");
        assert_eq!(output, [0.0; 16]);
        if case == 3 {
            assert!(reader.current.is_some());
        }
        if case == 4 {
            assert!(ticket.failed.load(Ordering::Acquire));
        }
        drop(held_producer);
        executor.stop();
    }
}

#[test]
fn text_producer_cancellation_and_empty_speech_do_not_publish_pcm() {
    for case in 0..3 {
        let mut executor = TextExecutor::prepare(1, preparer(Arc::default())).unwrap();
        let reader = executor
            .register("1000", message(1, String::new()).origin)
            .unwrap();
        let body = if case == 2 { "empty" } else { "A waiting" };
        assert_eq!(
            executor.admit(message(1, body.into()), speech()),
            Admission::Accepted
        );
        let job = executor.state.jobs.pop().unwrap();
        match case {
            0 => job.origin.cancel(),
            1 => job.ticket.failed.store(true, Ordering::Release),
            _ => {}
        }
        assert_eq!(
            produce(&executor.state, &job),
            Err(if case == 2 {
                MediaError::InvalidOutput
            } else {
                MediaError::Cancelled
            })
        );
        assert!(reader.ready.is_empty());
        drop(job);
        executor.stop();
    }
}

#[test]
fn text_cancelled_jobs_release_admission_without_failure_reports() {
    for (started, buffered) in [(false, false), (true, false), (true, true)] {
        let state = Arc::new(SpeechFixture::default());
        let mut executor = TextExecutor::prepare(1, preparer(Arc::clone(&state))).unwrap();
        let reader = executor
            .register("1000", message(1, String::new()).origin)
            .unwrap();
        assert_eq!(
            executor.admit(message(1, "A waiting".into()), speech()),
            Admission::Accepted
        );
        if started {
            executor.start_with(|| Ok(produce)).unwrap();
            until(|| !state.opened.lock().unwrap().is_empty());
        }
        // Hold the handoff until the first source sample has actually reached the ring.
        // A retired origin must not publish even an already buffered prefix.
        let handoff = buffered.then(|| {
            let pending = reader.origin.ready.lock().unwrap();
            state.release.store(true, Ordering::Release);
            until(|| executor.origins()[0].occupancy_samples > 0);
            pending
        });
        executor.cancel(reader.origin());
        drop(handoff);
        executor.start_with(|| Ok(produce)).unwrap();
        until(|| reader.origin.pending.load(Ordering::Acquire) == 0);
        assert!(reader.ready.is_empty());
        assert_eq!(executor.observation().failures, 0);
        assert!(executor.take_failure().is_none());
        if !started {
            assert!(state.opened.lock().unwrap().is_empty());
        }
        executor.stop();
    }
}

#[test]
fn text_job_claim_waits_for_both_sequence_and_previous_worker_release() {
    let mut executor = TextExecutor::prepare(1, preparer(Arc::default())).unwrap();
    let reader = executor
        .register("1000", message(1, String::new()).origin)
        .unwrap();
    assert!(!reader.origin.claim(2));
    assert!(reader.origin.claim(1));
    reader.origin.next.store(2, Ordering::Release);
    assert!(
        !reader.origin.claim(2),
        "previous producer has not released its claim"
    );
    reader.origin.running.store(false, Ordering::Release);
    assert!(reader.origin.claim(2));
    executor.stop();
}

// The existing FFI fixture still exercises quotas, ordering, cancellation and
// finite playout. Only this test module can substitute it for a remote producer.
impl Source for SpeechStream {
    fn rate(&self) -> u32 {
        self.sample_rate_hz()
    }

    fn read(
        &mut self,
        chunk: &mut [f32; 4096],
        cancelled: &impl Fn() -> bool,
    ) -> Result<usize, MediaError> {
        SpeechStream::read(self, chunk, cancelled)
    }
}

fn produce(state: &State, job: &Job) -> Result<(), MediaError> {
    let deadline = Instant::now() + Duration::from_millis(u64::from(state.preparer.timeout_ms));
    let stream = state.preparer.open_speech_stream(&SpeechRequest {
        text: job.text(),
        model: &job.speech.model,
        speed_percent: job.speech.speed_percent,
        level_db: job.speech.level_db,
        cancellation: &Cancellation::default(),
    })?;
    relay(job, stream, || job.cancelled(state, deadline), || true)
}

impl TextExecutor {
    fn fixture(count: usize, media: NativeMediaPreparer) -> Result<Self, MediaError> {
        let mut executor = Self::prepare(count, media)?;
        executor.start_with(|| Ok(produce))?;
        Ok(executor)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn use_confirmed_fixture(
        &mut self,
        set: Arc<crate::media::speech_control::ConfirmedSet>,
    ) {
        // Exercise the first real adoption's binding, without a live service.
        let configuration = self.configuration.clone().expect("initial station");
        let media = self.state.preparer.clone();
        let bindings = set.bindings().unwrap();
        media.speech_selection.publish(Some(Arc::clone(&set)));
        media.speech_selection.acknowledge_for_test(Some(set));
        assert!(self.state.origins.lock().unwrap().is_empty());
        self.stop();
        *self = Self::prepare(self.node_count, media).unwrap();
        self.bind_configuration(Some(&configuration));
        self.start_with(|| {
            let bindings = Arc::clone(&bindings);
            Ok(move |state: &State, job: &Job| {
                literal::issue(state, job, |scope, model, request, _, _| {
                    let row = bindings
                        .iter()
                        .find(|voice| voice.model == model && voice.port == scope.port)
                        .unwrap();
                    assert!(request.literal && !request.prewarm);
                    assert_eq!(request.valid_from, None);
                    state.preparer.open_speech_stream(&SpeechRequest {
                        text: request.text.as_str(),
                        model: &row.selector,
                        speed_percent: request.speed_percent,
                        level_db: request.level_db,
                        cancellation: &Cancellation::default(),
                    })
                })
            })
        })
        .unwrap();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linked_text_uses_the_registered_port_and_a_single_ack_through_first_pcm() {
    use crate::{
        fixture::station::{LOCAL, SECOND_LOCAL, SITE, prepare},
        media::speech_control::ConfirmedSet,
    };
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::json;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let profile = prepare(
        &[(LOCAL, "one", json!({})), (SECOND_LOCAL, "two", json!({}))],
        &[
            (
                LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                SECOND_LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"other"}}),
            ),
            (
                SITE,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
            ),
        ],
    );
    let mut host = crate::host::tests::prewarm_station(profile);
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let owners = host
        .runtime
        .confirm_station_replacements_with_media(&configuration)
        .unwrap();
    let set = ConfirmedSet::capture(owners, Arc::clone(&configuration)).unwrap();
    let bindings = set.bindings().unwrap();
    let port = SECOND_LOCAL.parse().unwrap();
    let owner = set.origin(port).unwrap();
    let publisher = &host.media.speech_selection;
    publisher.publish(Some(Arc::clone(&set)));
    let reack = || {
        publisher.acknowledge_for_test(None);
        publisher.acknowledge_for_test(Some(Arc::clone(&set)));
    };
    reack();
    let mut executor = TextExecutor::prepare(2, host.media.clone()).unwrap();
    executor.bind_configuration(Some(&configuration));
    let mut incoming = message(3, "unaltered wire body".into());
    incoming.origin.station_generation = u64::MAX;
    let mut reader = executor
        .register(SECOND_LOCAL, incoming.origin.clone())
        .unwrap();

    struct Samples<F> {
        on_read: Option<F>,
        first_chunk: bool,
    }
    impl<F: FnOnce()> Source for Samples<F> {
        fn rate(&self) -> u32 {
            22_050
        }

        fn read(
            &mut self,
            chunk: &mut [f32; 4096],
            _: &impl Fn() -> bool,
        ) -> Result<usize, MediaError> {
            if std::mem::take(&mut self.first_chunk) {
                chunk[..147].fill(0.25);
                return Ok(147);
            }
            let Some(on_read) = self.on_read.take() else {
                return Ok(0);
            };
            on_read();
            chunk[..294].fill(0.25);
            Ok(294)
        }
    }

    // A late ACK cannot activate a missing or retired offer. The bounded
    // IPC reader also permits an explicit empty EOF, invalid for speech.
    for (model, withdraw, expected) in [
        ("./voice.onnx", false, MediaError::Unavailable),
        ("voice.onnx", true, MediaError::Cancelled),
        ("voice.onnx", false, MediaError::InvalidOutput),
    ] {
        let mut source = speech();
        source.model = model.into();
        assert_eq!(
            executor.admit(incoming.clone(), source),
            Admission::Accepted
        );
        let job = executor.state.jobs.pop().unwrap();
        if withdraw {
            reack();
        }
        let result = literal::issue(&executor.state, &job, |_, _, _, _, _| {
            assert_eq!(expected, MediaError::InvalidOutput);
            Ok(Samples::<fn()> {
                on_read: None,
                first_chunk: false,
            })
        });
        assert_eq!(result, Err(expected));
        assert!(reader.ready.is_empty());
    }

    // Withdraw before publication, between chunks, or only after EOF.
    for (withdraw, mid_stream) in [(true, false), (false, true), (false, false)] {
        let mut source = speech();
        source.text = "Localized attribution, 1.25.".into();
        assert_eq!(
            executor.admit(incoming.clone(), source),
            Admission::Accepted
        );
        let job = executor.state.jobs.pop().unwrap();
        let result = literal::issue(&executor.state, &job, |scope, model, request, budget, _| {
            assert_eq!(scope.port, port.uuid());
            assert_eq!(scope.generation, owner.generation());
            assert_eq!(scope.catalog, owner.catalog_correlation().unwrap());
            assert!(
                bindings
                    .iter()
                    .any(|b| b.port == scope.port && b.model == model)
            );
            assert_eq!(request.text.as_str(), "Localized attribution, 1.25.");
            assert_eq!((request.speed_percent, request.level_db), (100, -6));
            assert!(request.literal && !request.prewarm && request.valid_from.is_none());
            assert!(!budget.is_zero() && budget <= Duration::from_secs(1));
            Ok(Samples {
                on_read: Some(|| {
                    assert_eq!(reader.ready.is_empty(), withdraw);
                    if withdraw || mid_stream {
                        let permit = &job.offer.as_ref().unwrap().2;
                        assert!(permit.current());
                        reack();
                        assert!(!permit.current());
                    }
                }),
                first_chunk: !withdraw,
            })
        });
        if withdraw {
            assert_eq!(result, Err(MediaError::Cancelled));
            assert!(reader.ready.is_empty());
        } else {
            result.unwrap();
            // A completed finite reply is already local. A later ACK must
            // neither discard its tail nor replay it under the new selection.
            reack();
            assert_eq!(executor.origins()[0].source_rate_hz, 22_050);
            let mut ready = reader.ready.pop().unwrap();
            let mut rendered = 0;
            while !ready.reader.finished(false) {
                assert!(ready.reader.render_sample().unwrap().is_some());
                rendered += 1;
                assert!(rendered < 2_000);
            }
            assert_eq!(rendered, ready.delay + 960);
            assert!(reader.ready.is_empty());
        }
    }

    // An acknowledged offer cannot outlive its queued link origin.
    assert_eq!(
        executor.admit(incoming.clone(), speech()),
        Admission::Accepted
    );
    let job = executor.state.jobs.pop().unwrap();
    assert!(job.offer.as_ref().unwrap().2.current());
    executor.cancel(&incoming.origin);
    let result = literal::issue::<Samples<fn()>>(&executor.state, &job, |_, _, _, _, _| {
        panic!("opened speech after link cancellation")
    });
    assert_eq!(result, Err(MediaError::Cancelled));
    assert!(reader.ready.is_empty());
    drop(job);
    assert_eq!(executor.observation().pending, 0);
    executor.stop();
    assert!(executor.configuration.is_none());
    assert!(host.fixture_stop(20));
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires separate installed paired-systemd speech companion fixture"]
fn installed_linked_text_uses_literal_service_transport() {
    use crate::{
        fixture::station::{LOCAL, SITE, prepare},
        media::speech_control::ConfirmedSet,
    };
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::json;
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let model = "/usr/share/rpt-advanced/voices/amy-low/amy-low.sherpa.onnx";
    assert!(Path::new(model).is_file());
    let profile = prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (
                LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                SITE,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":model,"level_db":-6}}),
            ),
        ],
    );
    let mut host = crate::host::tests::prewarm_station(profile);
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let set = ConfirmedSet::capture(
        host.runtime
            .confirm_station_replacements_with_media(&configuration)
            .unwrap(),
        Arc::clone(&configuration),
    )
    .unwrap();
    let publisher = host.media.speech_selection.clone();
    publisher.publish(Some(set));
    let mut connection = publisher.start(Duration::from_secs(3)).unwrap();
    let mut client = publisher.client();
    let until = Instant::now() + Duration::from_secs(5);
    while client.acknowledged(&configuration).is_none() {
        assert!(
            Instant::now() < until,
            "real speech companion did not acknowledge selection"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let mut preparer = host.media.clone();
    preparer.timeout_ms = 5_000;
    let mut executor = TextExecutor::prepare(1, preparer).unwrap();
    executor.bind_configuration(Some(&configuration));
    executor.start().unwrap();
    let text = message(1, "Hello.".into());
    let mut reader = executor.register(LOCAL, text.origin.clone()).unwrap();
    let mut source = speech();
    source.model = model.into();
    assert_eq!(executor.admit(text, source), Admission::Accepted);

    // Advance the actual local PCM consumer at its natural 48 kHz cadence.
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut peak = 0.0_f32;
    let mut rendered = 0;
    while executor.observation().pending != 0 {
        let mut block = [0.0_f32; 480];
        if reader.render(&mut block) {
            rendered += block.len();
            peak = block.iter().fold(peak, |max, sample| max.max(sample.abs()));
            assert!(block.iter().all(|sample| sample.is_finite()));
        }
        assert_eq!(executor.observation().failures, 0);
        assert!(
            Instant::now() < deadline,
            "installed linked text did not finish"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(rendered >= 480 && peak > 0.0001 && peak <= 1.0);
    assert_eq!(executor.observation().failures, 0);
    executor.stop();
    connection.request_stop();
    drop(connection);
    assert!(host.fixture_stop(20));
}

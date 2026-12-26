use super::*;
use rpt_advanced_core::{
    media::Cancellation,
    runtime::{NativeFilePreparer as _, NativeSpeechPreparer as _},
};
use rptadv_file_adapter::abi as file_abi;
use rptadv_file_adapter::rptadv_file_adapter_descriptor;
use rptadv_speech_adapter::abi as speech_abi;
use rptadv_speech_adapter::rptadv_speech_adapter_descriptor;
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

#[test]
fn finite_source_count_preserves_the_shared_ring_api_limit() {
    assert_eq!(super::validate_source_count(u64::from(u32::MAX)), Ok(()));
    assert_eq!(
        super::validate_source_count(u64::from(u32::MAX) + 1),
        Err(MediaError::InvalidOutput)
    );
}

#[test]
fn incomplete_media_worker_start_can_be_retried_for_a_station() {
    use super::text::tests::{SpeechFixture, preparer};
    use rpt_advanced_core::runtime::NativeMediaPreparer as _;

    let adapter = preparer(Arc::new(SpeechFixture::default()));
    // Refuse the first setup worker after the cleanup workers already exist.
    worker::Lifecycle::refuse_next_open_worker_start();
    assert!(matches!(adapter.station("1000", 1), Err(MediaError::Io)));
    assert!(adapter.lifecycle.lock().unwrap().is_none());

    let mut station = adapter.station("1000", 1).unwrap();
    station.start().unwrap();
    let workers = Arc::clone(adapter.lifecycle.lock().unwrap().as_ref().unwrap());
    let mut replacement = adapter.station("1001", 2).unwrap();
    replacement.start().unwrap();
    assert!(Arc::ptr_eq(
        &workers,
        adapter.lifecycle.lock().unwrap().as_ref().unwrap()
    ));
}

#[test]
fn finite_speech_stream_retains_context_and_returns_source_pcm_incrementally() {
    use crate::{
        fixture::station::{LOCAL, prepare},
        management::{Fault, speech_voices::probe},
    };
    use rpt_advanced_core::{config::resources::candidate::ResourceKind, media::SpeechSource};
    use serde_json::json;
    use std::{
        thread,
        time::{Duration, Instant},
    };

    static CLOSED: AtomicUsize = AtomicUsize::new(0);
    static STEPS: AtomicUsize = AtomicUsize::new(0);
    static DESTROYED: AtomicUsize = AtomicUsize::new(0);
    static WARM_ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
    static WARM_BLOCKED: AtomicUsize = AtomicUsize::new(0);
    static WARM_CANCELLED: AtomicUsize = AtomicUsize::new(0);
    struct Stream {
        rate: u32,
        position: usize,
        emits_pcm: bool,
        warm_attempt: usize,
    }
    unsafe extern "C" fn open(
        _: *const c_void,
        request: *const ffi::rptadv_media_speech_request,
        _: *const ffi::rptadv_media_cancellation,
        stream: *mut *mut c_void,
    ) -> i32 {
        let request = unsafe { &*request };
        let model = unsafe { CStr::from_ptr(request.model) }.to_bytes();
        let text = unsafe { CStr::from_ptr(request.text) };
        let warm_attempt = if model == b"scheduler.onnx" {
            assert!(matches!(
                text.to_bytes(),
                b"tick" | b"expiry" | b"successor" | b"reselected"
            ));
            assert_eq!(request.level_db, 0);
            WARM_ATTEMPTS.fetch_add(1, Ordering::AcqRel) + 1
        } else if model == b"static-scheduler.onnx" {
            if text == c"Static notice." {
                WARM_ATTEMPTS.fetch_add(1, Ordering::AcqRel) + 1
            } else {
                0
            }
        } else if model.starts_with(b"probe-") {
            assert_eq!(text, c"Test.");
            assert_eq!(request.level_db, 0);
            0
        } else if model == b"mixed-rate.onnx" {
            assert!(matches!(
                text.to_bytes(),
                b"Station ready." | b"Coverage clear."
            ));
            assert_eq!(request.level_db, 0);
            0
        } else {
            assert_eq!(text, c"literal ${time}; $(not a command)");
            assert!(matches!(request.level_db, -6 | 0));
            0
        };
        assert_eq!(request.speed_percent, 100);
        if model == b"probe-rejected.onnx" {
            return -4;
        }
        let rate = match (model, text.to_bytes()) {
            (b"invalid.onnx" | b"probe-invalid-rate.onnx", _) => 0,
            (b"mixed-rate.onnx", b"Coverage clear.") => 16_000,
            _ => 22_050,
        };
        unsafe {
            *stream = Box::into_raw(Box::new(Stream {
                rate,
                position: 0,
                emits_pcm: model != b"probe-empty.onnx",
                warm_attempt,
            }))
            .cast();
        }
        0
    }
    unsafe extern "C" fn read(
        handle: *mut c_void,
        cancel: *const ffi::rptadv_media_cancellation,
        out: *mut f32,
        _: usize,
        event: *mut ffi::rptadv_media_step,
    ) -> i32 {
        let cancel = unsafe { &*cancel };
        if unsafe { cancel.is_cancelled.unwrap()(cancel.context) } != 0 {
            return -6;
        }
        STEPS.fetch_add(1, Ordering::Relaxed);
        let stream = unsafe { &mut *handle.cast::<Stream>() };
        if stream.position == 1 && matches!(stream.warm_attempt, 1 | 3 | 5..=8) {
            let deadline = Instant::now() + Duration::from_secs(8);
            WARM_BLOCKED.store(stream.warm_attempt, Ordering::Release);
            while unsafe { cancel.is_cancelled.unwrap()(cancel.context) } == 0 {
                if Instant::now() >= deadline {
                    return -4;
                }
                thread::sleep(Duration::from_millis(1));
            }
            WARM_CANCELLED.store(stream.warm_attempt, Ordering::Release);
            return if stream.warm_attempt == 8 { -4 } else { -6 };
        }
        let (kind, sample_rate_hz, samples) = match stream.position {
            0 => (1, stream.rate, 0),
            1 if stream.emits_pcm => {
                unsafe {
                    *out = 0.25;
                }
                (2, 0, 1)
            }
            _ => (3, 0, 0),
        };
        unsafe {
            *event = ffi::rptadv_media_step {
                kind,
                sample_rate_hz,
                samples,
            };
        }
        stream.position += 1;
        0
    }
    unsafe extern "C" fn close(handle: *mut c_void) {
        drop(unsafe { Box::from_raw(handle.cast::<Stream>()) });
        CLOSED.fetch_add(1, Ordering::Relaxed);
    }
    unsafe extern "C" fn destroy(_: *mut c_void) {
        DESTROYED.fetch_add(1, Ordering::Relaxed);
    }
    let mut preparer =
        NativeMediaPreparer::new(Path::new("unused"), Path::new("unused"), 30000).unwrap();
    preparer.speech = Arc::new(Context {
        pcm: Default::default(),
        handle: NonNull::new(std::ptr::dangling_mut::<c_void>()).unwrap(),
        destroy,
        step_stream: read,
        close_stream: close,
        open_file: None,
        fixture_prompts: false,
        open_speech: Some(open),
    });
    let warm = SpeechSource {
        text: "literal ${time}; $(not a command)".into(),
        model: "voice.onnx".into(),
        speed_percent: 100,
        level_db: -6,
    };
    let checks = AtomicUsize::new(0);
    assert_eq!(
        preparer.warm_speech(&warm, &|| checks.fetch_add(1, Ordering::Relaxed) >= 2),
        Err(MediaError::Cancelled)
    );
    assert_eq!(preparer.warm_speech(&warm, &|| false), Ok(()));
    assert_eq!(CLOSED.load(Ordering::Relaxed), 2);
    let mut quieter = warm.clone();
    quieter.level_db = -12;
    let cached = preparer
        .speech
        .render_speech(&quieter, None, 0, &|| false)
        .unwrap();
    assert!((cached.samples()[0] - 0.25 * 10_f32.powf(-0.6)).abs() < 1e-6);
    assert_eq!(
        CLOSED.load(Ordering::Relaxed),
        2,
        "playback reuses unscaled prewarmed PCM"
    );
    let token = Cancellation::default();
    assert!(matches!(
        preparer.open_speech_stream(&SpeechRequest {
            text: "literal ${time}; $(not a command)",
            model: Path::new("invalid.onnx"),
            speed_percent: 100,
            level_db: -6,
            cancellation: &token
        }),
        Err(MediaError::InvalidOutput)
    ));
    for (model, expected, closes) in [
        ("probe-ready.onnx", Ok(()), 1),
        ("probe-empty.onnx", Err(Fault::Invalid), 1),
        ("probe-invalid-rate.onnx", Err(Fault::Invalid), 1),
        ("probe-rejected.onnx", Err(Fault::Invalid), 0),
    ] {
        let before = CLOSED.load(Ordering::Relaxed);
        assert_eq!(
            probe(&preparer, Path::new(model), &|| false),
            expected,
            "{model}"
        );
        assert_eq!(CLOSED.load(Ordering::Relaxed) - before, closes, "{model}");
    }
    let model = Path::new("probe-ready.onnx");
    let before = CLOSED.load(Ordering::Relaxed);
    assert_eq!(probe(&preparer, model, &|| true), Err(Fault::Unavailable));
    assert_eq!(CLOSED.load(Ordering::Relaxed), before);
    let checks = AtomicUsize::new(0);
    assert_eq!(
        probe(&preparer, model, &|| {
            checks.fetch_add(1, Ordering::Relaxed) >= 2
        }),
        Err(Fault::Invalid)
    );
    assert_eq!(checks.load(Ordering::Relaxed), 3);
    assert_eq!(CLOSED.load(Ordering::Relaxed), before + 1);

    let serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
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
                LOCAL,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"scheduler.onnx"}}),
            ),
        ],
    );
    let (scheduler, mut station, owner) =
        prewarm::Prewarm::with_provider_fixture(preparer.clone(), profile);
    let source = |text| SpeechSource {
        text: format!("\u{2067}{text}\u{2069}"),
        model: "scheduler.onnx".into(),
        speed_percent: 100,
        level_db: 0,
    };
    let voice = speech_disk::DiskCache::voice_key(Path::new("scheduler.onnx"));
    let cached = |text, window, now| {
        let key = speech::Key::new(voice, 100, text, Some(window));
        preparer.speech.pcm.lookup(key, now).is_some()
    };
    let until = |description: &str, ready: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !ready() {
            assert!(Instant::now() < deadline, "{description}");
            thread::sleep(Duration::from_millis(1));
        }
    };
    preparer.expire_speech(10);
    scheduler.observe_clock(10);
    scheduler.schedule(vec![(owner.clone(), source("tick"), (0, 60))]);
    until(
        "scheduler did not begin warming the first clock clip",
        &|| WARM_BLOCKED.load(Ordering::Acquire) == 1,
    );
    let foreground = preparer.activity.begin();
    until(
        "foreground activity did not cancel speculative speech",
        &|| WARM_CANCELLED.load(Ordering::Acquire) == 1,
    );
    assert!(!cached("tick", (0, 60), 10));
    assert_eq!(WARM_ATTEMPTS.load(Ordering::Acquire), 1);
    drop(foreground);
    until(
        "valid clock clip was not retried after foreground audio",
        &|| cached("tick", (0, 60), 10),
    );

    preparer.expire_speech(60);
    scheduler.observe_clock(60);
    assert!(!cached("tick", (0, 60), 60));
    assert!(!cached("tick", (0, 60), 10));
    scheduler.schedule(vec![(owner.clone(), source("expiry"), (60, 120))]);
    until("scheduler did not begin the next clock clip", &|| {
        WARM_BLOCKED.load(Ordering::Acquire) == 3
    });
    preparer.expire_speech(120);
    scheduler.observe_clock(120);
    until("invalid clock clip was not cancelled at expiry", &|| {
        WARM_CANCELLED.load(Ordering::Acquire) == 3
    });
    assert!(!cached("expiry", (60, 120), 120));
    assert!(!cached("expiry", (60, 120), 119));
    scheduler.schedule(vec![(owner.clone(), source("successor"), (120, 180))]);
    until(
        "scheduler did not advance past the expired clock clip",
        &|| cached("successor", (120, 180), 120),
    );
    scheduler.schedule(vec![(owner.clone(), source("reselected"), (120, 180))]);
    until("clock clip did not start before reselecting", &|| {
        WARM_BLOCKED.load(Ordering::Acquire) == 5
    });
    scheduler.select(Arc::clone(station.runtime.modular_configuration().unwrap()));
    scheduler.schedule(vec![(owner.clone(), source("reselected"), (120, 180))]);
    until(
        "current clock clip was not retried after reselecting",
        &|| WARM_BLOCKED.load(Ordering::Acquire) == 6,
    );
    assert_eq!(WARM_CANCELLED.load(Ordering::Acquire), 5);

    scheduler.request_stop();
    until("speech warm worker did not stop", &|| {
        scheduler.is_finished()
    });
    drop(scheduler);
    assert!(station.fixture_stop(20));
    assert_eq!(WARM_CANCELLED.load(Ordering::Acquire), 6);
    assert_eq!(WARM_ATTEMPTS.load(Ordering::Acquire), 6);
    assert!(!cached("reselected", (120, 180), 120));

    let configuration = prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (
                LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                LOCAL,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"static-scheduler.onnx"}}),
            ),
            (
                LOCAL,
                ResourceKind::Identifier,
                "id",
                json!({
                    "speech":{"text":"Static notice.","model":"static-scheduler.onnx"},
                    "morse":{"text":"ID"}
                }),
            ),
        ],
    );
    let model = Path::new("static-scheduler.onnx");
    assert!(configuration.runtime().speech_prewarm().iter().any(|clip| {
        clip.model == model && clip.speed_percent == 100 && clip.text == "Static notice."
    }));
    let voice = speech_disk::DiskCache::voice_key(model);
    let key = speech::Key::new(voice, 100, "Static notice.", None);
    let (scheduler, mut station, _) =
        prewarm::Prewarm::with_provider_fixture(preparer.clone(), configuration);
    for attempt in [7, 8] {
        until("static identifier synthesis did not start", &|| {
            WARM_BLOCKED.load(Ordering::Acquire) == attempt
        });
        let foreground = preparer.activity.begin();
        until(
            "foreground audio did not interrupt static synthesis",
            &|| WARM_CANCELLED.load(Ordering::Acquire) == attempt,
        );
        assert!(preparer.speech.pcm.lookup(key, 120).is_none());
        drop(foreground);
    }
    until("interrupted static identifier was not retried", &|| {
        preparer.speech.pcm.lookup(key, 120).is_some()
    });
    assert_eq!(WARM_ATTEMPTS.load(Ordering::Acquire), 9);
    drop(scheduler);
    assert!(station.fixture_stop(20));
    drop(serial);

    let render = |text: &str| {
        let source = SpeechSource {
            text: text.into(),
            model: "mixed-rate.onnx".into(),
            speed_percent: 100,
            level_db: 0,
        };
        preparer.speech.render_speech(&source, None, 0, &|| false)
    };
    let before = CLOSED.load(Ordering::Relaxed);
    assert!(matches!(
        render("Station ready. Coverage clear."),
        Err(MediaError::InvalidOutput)
    ));
    assert_eq!(CLOSED.load(Ordering::Relaxed) - before, 2);
    for (text, rate) in [("Station ready.", 22_050), ("Coverage clear.", 16_000)] {
        let clip = render(text).unwrap();
        assert_eq!(clip.sample_rate_hz(), rate);
        assert_eq!(clip.samples(), &[0.25]);
    }
    assert_eq!(CLOSED.load(Ordering::Relaxed) - before, 2);

    let before = CLOSED.load(Ordering::Relaxed);
    let mut stream = preparer
        .open_speech_stream(&SpeechRequest {
            text: "literal ${time}; $(not a command)",
            model: Path::new("voice.onnx"),
            speed_percent: 100,
            level_db: -6,
            cancellation: &Cancellation::default(),
        })
        .unwrap();
    drop(preparer);
    assert_eq!(DESTROYED.load(Ordering::Relaxed), 0);
    assert_eq!(stream.sample_rate_hz(), 22050);
    let mut block = [0.0; 8];
    assert_eq!(
        stream.read(&mut [], &|| false),
        Err(MediaError::InvalidRequest)
    );
    assert_eq!(stream.read(&mut block, &|| false), Ok(1));
    assert_eq!(block[0], 0.25);
    assert_eq!(stream.read(&mut block, &|| false), Ok(0));
    let steps = STEPS.load(Ordering::Relaxed);
    assert_eq!(stream.read(&mut block, &|| false), Ok(0));
    assert_eq!(STEPS.load(Ordering::Relaxed), steps);
    assert_eq!(
        stream.read(&mut block, &|| true),
        Err(MediaError::Cancelled)
    );
    drop(stream);
    assert_eq!(CLOSED.load(Ordering::Relaxed), before + 1);
    assert_eq!(DESTROYED.load(Ordering::Relaxed), 1);
}

impl NativeMediaPreparer {
    pub(crate) fn new(ffmpeg: &Path, piper: &Path, timeout_ms: u32) -> Result<Self, MediaError> {
        // SAFETY: the linked descriptor has a process-lifetime readable ABI prefix.
        unsafe {
            Self::from_descriptors(
                rptadv_file_adapter_descriptor().cast(),
                rptadv_speech_adapter_descriptor().cast(),
                ffmpeg,
                piper,
                timeout_ms,
                (no_reaper, no_reaper),
            )
        }
    }
}

extern "C" fn no_reaper() {}

#[test]
fn offline_media_resampling_preserves_peaks_without_clipping() {
    let token = Cancellation::default();
    let samples: Vec<_> = (0..4096)
        .map(|i| if i % 16 < 8 { 0.9375 } else { -0.9375 })
        .collect();
    let quiet: Vec<_> = samples.iter().map(|sample| sample / 4.0).collect();
    for rate in [22_050, 44_100] {
        let actual = native(rate, &samples, &token).unwrap();
        let reference = native(rate, &quiet, &token).unwrap();
        let mut expected: Vec<_> = reference
            .samples()
            .iter()
            .map(|sample| sample * 4.0)
            .collect();
        assert!(expected.iter().any(|sample| sample.abs() > 1.0));
        let mut peak = rpt_advanced_core::audio::PeakGuard::new(48_000);
        for block in expected.chunks_mut(960) {
            peak.apply(block);
        }
        assert_eq!(actual.samples().len(), expected.len());
        for (sample, expected) in actual.samples().iter().zip(expected) {
            assert!(sample.abs() <= 1.0);
            assert!(
                (sample - expected).abs() < 1e-5,
                "waveform changed at {rate} Hz"
            );
        }
    }
}

#[test]
fn finite_ring_conversion_preserves_duration_and_short_impulse_tail() {
    for (rate, input, length) in [
        (22050, vec![0.5; 2205], 4800),
        (44100, vec![0.5; 7], 8),
        (48000, vec![0.5; 100], 100),
        (8000, vec![0.5], 6),
        (96000, vec![0.5; 960], 480),
        (192000, vec![0.5; 1920], 480),
    ] {
        let result = native(rate, &input, &Cancellation::default()).unwrap();
        assert_eq!(result.sample_rate_hz(), 48000);
        assert_eq!(result.samples().len(), length);
        assert!(result.samples().last().unwrap().abs() > 0.0001);
        assert!(
            result
                .samples()
                .iter()
                .all(|v| v.is_finite() && v.abs() <= 1.0)
        );
    }
    let token = Cancellation::default();
    token.cancel();
    assert_eq!(native(22050, &[0.5], &token), Err(MediaError::Cancelled));
}

#[test]
fn incompatible_media_tables_are_rejected_before_context_creation() {
    let path = Path::new("unused");
    let file = unsafe { rptadv_file_adapter_descriptor().read() };
    let speech = unsafe { rptadv_speech_adapter_descriptor().read() };
    let open = |file: *const file_abi::Descriptor, speech: *const speech_abi::Descriptor| unsafe {
        NativeMediaPreparer::from_descriptors(
            file.cast(),
            speech.cast(),
            path,
            path,
            1,
            (no_reaper, no_reaper),
        )
    };
    let prefix = [8_u32, ffi::RPTADV_MEDIA_ABI_VERSION];
    for (f, s) in [
        (ptr::null(), ptr::from_ref(&speech)),
        (ptr::from_ref(&file), ptr::null()),
        (prefix.as_ptr().cast(), ptr::from_ref(&speech)),
        (ptr::from_ref(&file), prefix.as_ptr().cast()),
    ] {
        assert!(matches!(open(f, s), Err(MediaError::IncompatibleAdapter)));
    }
    let mut invalid = [file; 8];
    invalid[0].abi_version = 99;
    invalid[1].capability[0] = 0;
    invalid[2].create = None;
    invalid[3].destroy = None;
    invalid[4].open_file = None;
    invalid[5].step_stream = None;
    invalid[6].close_stream = None;
    invalid[7].struct_size = 8;
    for table in invalid {
        assert!(matches!(
            open(ptr::from_ref(&table), ptr::from_ref(&speech)),
            Err(MediaError::IncompatibleAdapter)
        ));
    }
    let mut invalid = [speech; 8];
    invalid[0].abi_version = 99;
    invalid[1].capability[0] = 0;
    invalid[2].create = None;
    invalid[3].destroy = None;
    invalid[4].open_speech = None;
    invalid[5].step_stream = None;
    invalid[6].close_stream = None;
    invalid[7].struct_size = 8;
    for table in invalid {
        assert!(matches!(
            open(ptr::from_ref(&file), ptr::from_ref(&table)),
            Err(MediaError::IncompatibleAdapter)
        ));
    }
    for (ffmpeg, piper, timeout) in [
        (Path::new("bad\0path"), path, 1),
        (path, Path::new("bad\0piper"), 1),
        (Path::new(""), path, 1),
        (path, Path::new(""), 1),
        (path, path, 0),
    ] {
        assert!(matches!(
            NativeMediaPreparer::new(ffmpeg, piper, timeout),
            Err(MediaError::InvalidRequest)
        ));
    }
    unsafe extern "C" fn empty_file_context(
        _: *const file_abi::RawConfig,
        _: *mut *mut c_void,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn empty_speech_context(
        _: *const speech_abi::RawConfig,
        _: *mut *mut c_void,
    ) -> i32 {
        0
    }
    let mut f = file;
    f.create = Some(empty_file_context);
    assert!(matches!(
        open(ptr::from_ref(&f), ptr::from_ref(&speech)),
        Err(MediaError::IncompatibleAdapter)
    ));
    let mut s = speech;
    s.create = Some(empty_speech_context);
    assert!(matches!(
        open(ptr::from_ref(&file), ptr::from_ref(&s)),
        Err(MediaError::IncompatibleAdapter)
    ));
}

#[test]
fn second_provider_creation_failure_destroys_only_the_first_owned_context() {
    static DESTROYED: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn create(
        config: *const file_abi::RawConfig,
        output: *mut *mut c_void,
    ) -> i32 {
        assert_eq!(
            unsafe { CStr::from_ptr((*config).executable) },
            c"file-only"
        );
        unsafe {
            *output = std::ptr::dangling_mut::<c_void>();
        }
        0
    }
    unsafe extern "C" fn destroy(context: *mut c_void) {
        assert_eq!(context as usize, 1);
        DESTROYED.fetch_add(1, Ordering::Relaxed);
    }
    unsafe extern "C" fn reject(config: *const speech_abi::RawConfig, _: *mut *mut c_void) -> i32 {
        assert_eq!(
            unsafe { CStr::from_ptr((*config).executable) },
            c"speech-only"
        );
        -3
    }
    let mut file = unsafe { rptadv_file_adapter_descriptor().read() };
    let mut speech = unsafe { rptadv_speech_adapter_descriptor().read() };
    file.create = Some(create);
    file.destroy = Some(destroy);
    speech.create = Some(reject);
    assert!(matches!(
        unsafe {
            NativeMediaPreparer::from_descriptors(
                ptr::from_ref(&file).cast(),
                ptr::from_ref(&speech).cast(),
                Path::new("file-only"),
                Path::new("speech-only"),
                1,
                (no_reaper, no_reaper),
            )
        },
        Err(MediaError::Io)
    ));
    assert_eq!(DESTROYED.load(Ordering::Relaxed), 1);
}

thread_local! {
    static RING_FAILURE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static PUSH_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CANCEL_DURING_RENDER: std::cell::Cell<*const Cancellation> = const { std::cell::Cell::new(ptr::null()) };
}
unsafe extern "C" fn ring_create(_: *const ffi::rpcr3_config, _: *mut *mut ffi::rpcr3_ring) -> i32 {
    if RING_FAILURE.get() == 0 { -1 } else { 0 }
}
unsafe extern "C" fn ring_push(_: *mut ffi::rpcr3_ring, _: *const f32, _: u64, _: *mut u64) -> i32 {
    if RING_FAILURE.get() == 0 { -1 } else { 0 }
}
unsafe extern "C" fn ring_render(_: *mut ffi::rpcr3_ring, _: *mut f32, _: *mut bool) -> i32 {
    let token = CANCEL_DURING_RENDER.get();
    if !token.is_null() {
        // SAFETY: the test keeps this token borrowed until synchronous conversion returns.
        unsafe { &*token }.cancel();
    }
    if RING_FAILURE.get() == 0 { -1 } else { 0 }
}
unsafe extern "C" fn failed_output_delay(_: *const ffi::rpcr3_ring, _: *mut u64) -> i32 {
    -1
}
unsafe extern "C" fn fail_padding_push(
    _: *mut ffi::rpcr3_ring,
    _: *const f32,
    frames: u64,
    accepted: *mut u64,
) -> i32 {
    let call = PUSH_CALLS.get();
    PUSH_CALLS.set(call + 1);
    unsafe { *accepted = frames };
    if call == 0 { 0 } else { -1 }
}
unsafe extern "C" fn overaccept_padding_push(
    _: *mut ffi::rpcr3_ring,
    _: *const f32,
    frames: u64,
    accepted: *mut u64,
) -> i32 {
    let call = PUSH_CALLS.get();
    PUSH_CALLS.set(call + 1);
    unsafe { *accepted = if call == 0 { frames } else { frames + 1 } };
    0
}

#[test]
fn finite_conversion_rejects_broken_ring_contracts_and_bounded_storage_failure() {
    let token = Cancellation::default();
    let convert = |pointer| {
        // SAFETY: every non-null table below is retained for process lifetime.
        unsafe { native_with_descriptor(48000, &[0.5], &token, pointer) }
    };
    assert_eq!(convert(ptr::null()), Err(MediaError::IncompatibleAdapter));
    // SAFETY: installed immutable descriptor has its complete current ABI layout.
    let original = unsafe { *ffi::rpcr3_descriptor() };
    for case in 0..11 {
        let mut api = original;
        match case {
            0 => api.struct_size = 8,
            1 => api.abi_version = 2,
            2 => api.capability_name = ptr::null(),
            3 => api.capability_name = c"other".as_ptr(),
            4 => api.ring_create = None,
            5 => api.ring_destroy = None,
            6 => api.ring_producer_push = None,
            7 => api.ring_consumer_render_sample = None,
            10 => api.ring_output_delay = None,
            _ => {
                RING_FAILURE.set(case - 8);
                api.ring_create = Some(ring_create);
            }
        }
        assert_eq!(
            convert(Box::leak(Box::new(api))),
            Err(MediaError::IncompatibleAdapter)
        );
    }
    for failure in 0..2 {
        RING_FAILURE.set(failure);
        for push in [false, true] {
            let mut api = original;
            if push {
                api.ring_producer_push = Some(ring_push);
            } else {
                api.ring_consumer_render_sample = Some(ring_render);
            }
            assert_eq!(
                convert(Box::leak(Box::new(api))),
                Err(MediaError::InvalidOutput)
            );
        }
    }
    let mut api = original;
    api.ring_consumer_render_sample = Some(ring_render);
    CANCEL_DURING_RENDER.set(&token);
    assert_eq!(
        convert(Box::leak(Box::new(api))),
        Err(MediaError::Cancelled)
    );
    CANCEL_DURING_RENDER.set(ptr::null());
    assert_eq!(
        crate::fixture::fail_allocation(size_of::<f32>(), || native(
            48000,
            &[0.5],
            &Cancellation::default()
        )),
        Err(MediaError::Io)
    );
}

#[test]
fn cancelling_after_the_first_native_push_stops_finite_conversion() {
    thread_local! {
        static TOKEN: Cancellation = Cancellation::default();
    }
    unsafe extern "C" fn push(
        ring: *mut ffi::rpcr3_ring,
        samples: *const f32,
        frames: u64,
        accepted: *mut u64,
    ) -> i32 {
        // SAFETY: forward the unchanged arguments to the released ring that owns this handle.
        let code = unsafe {
            ((*ffi::rpcr3_descriptor()).ring_producer_push.unwrap())(
                ring, samples, frames, accepted,
            )
        };
        PUSH_CALLS.set(PUSH_CALLS.get() + 1);
        TOKEN.with(Cancellation::cancel);
        code
    }

    // SAFETY: the linked descriptor is immutable and the copied callback table
    // lives through the synchronous conversion.
    let mut api = unsafe { *ffi::rpcr3_descriptor() };
    api.ring_producer_push = Some(push);
    PUSH_CALLS.set(0);
    // SAFETY: the local descriptor and its released ring callbacks are live for this call.
    let result =
        TOKEN.with(|token| unsafe { native_with_descriptor(22_050, &[0.25; 1024], token, &api) });
    assert_eq!(result, Err(MediaError::Cancelled));
    assert_eq!(PUSH_CALLS.get(), 1);
}

#[test]
fn finite_conversion_rejects_delay_and_context_refill_failures() {
    let token = Cancellation::default();
    let convert = |api| unsafe { native_with_descriptor(48000, &[0.5], &token, api) };
    let original = unsafe { *ffi::rpcr3_descriptor() };

    let mut api = original;
    api.ring_output_delay = Some(failed_output_delay);
    assert_eq!(
        convert(Box::leak(Box::new(api))),
        Err(MediaError::InvalidOutput)
    );

    for callback in [fail_padding_push as _, overaccept_padding_push as _] {
        PUSH_CALLS.set(0);
        let mut api = original;
        api.ring_producer_push = Some(callback);
        assert_eq!(
            convert(Box::leak(Box::new(api))),
            Err(MediaError::InvalidOutput)
        );
        assert!(PUSH_CALLS.get() >= 2);
    }
}

#[test]
fn invalid_file_and_speech_strings_fail_before_provider_dispatch() {
    let path = Path::new("unused");
    let adapter = NativeMediaPreparer::new(path, path, 1).unwrap();
    let cancellation = Cancellation::default();
    assert_eq!(
        adapter.file(&FileRequest {
            path: Path::new("bad\0file"),
            cancellation: &cancellation
        }),
        Err(MediaError::InvalidRequest)
    );
    for (text, model) in [("bad\0speech", path), ("hello", Path::new("bad\0model"))] {
        assert_eq!(
            adapter.speech(&SpeechRequest {
                text,
                model,
                speed_percent: 100,
                level_db: 0,
                cancellation: &cancellation
            }),
            Err(MediaError::InvalidRequest)
        );
    }
}

#[test]
fn stream_preserves_provider_clock_and_rejects_invalid_sample_events() {
    use ffi::{
        rptadv_media_step_kind_RPTADV_MEDIA_STEP_EOF as EOF,
        rptadv_media_step_kind_RPTADV_MEDIA_STEP_FORMAT_READY as FORMAT,
        rptadv_media_step_kind_RPTADV_MEDIA_STEP_PENDING as PENDING,
        rptadv_media_step_kind_RPTADV_MEDIA_STEP_SAMPLES as SAMPLES,
    };
    type Events = std::vec::IntoIter<ffi::rptadv_media_step>;
    unsafe extern "C" fn step(
        stream: *mut c_void,
        _: *const ffi::rptadv_media_cancellation,
        output: *mut f32,
        _: usize,
        event: *mut ffi::rptadv_media_step,
    ) -> i32 {
        // SAFETY: the stream borrows this fixture's live iterator and writable output.
        let next = unsafe { (&mut *stream.cast::<Events>()).next() }.unwrap();
        unsafe {
            if next.kind == SAMPLES && next.samples != 0 {
                *output = 0.5;
            }
            *event = next;
        }
        0
    }
    unsafe extern "C" fn no_op(_: *mut c_void) {}
    let context = Arc::new(Context {
        pcm: Default::default(),
        handle: NonNull::dangling(),
        destroy: no_op,
        step_stream: step,
        close_stream: no_op,
        open_file: None,
        fixture_prompts: false,
        open_speech: None,
    });
    let cancellation = Cancellation::default();
    let control = raw_cancellation(&cancellation);
    let pending = || ffi::rptadv_media_step {
        kind: PENDING,
        sample_rate_hz: 0,
        samples: 0,
    };
    let mut block = [0.0];
    for (kind, samples) in [(SAMPLES, 1), (EOF, 0)] {
        let mut events = vec![
            pending(),
            ffi::rptadv_media_step {
                kind,
                sample_rate_hz: 0,
                samples,
            },
        ]
        .into_iter();
        let mut stream = context
            .open(|out| {
                // SAFETY: the stream uses this live iterator only in this block.
                unsafe { *out = std::ptr::from_mut(&mut events).cast() };
                0
            })
            .unwrap();

        assert_eq!(
            stream.await_format(&control),
            Err(MediaError::InvalidOutput)
        );
        assert!(stream.rate.is_none());
        assert!(!stream.has_pcm);
    }

    for (kind, sample_rate_hz, samples) in [
        (SAMPLES, 0, 1),
        (SAMPLES, 24_000, 1),
        (SAMPLES, 0, 0),
        (FORMAT, 48_000, 0),
    ] {
        let mut events = vec![
            pending(),
            ffi::rptadv_media_step {
                kind: FORMAT,
                sample_rate_hz: 48_000,
                samples: 0,
            },
            pending(),
            ffi::rptadv_media_step {
                kind,
                sample_rate_hz,
                samples,
            },
            pending(),
            ffi::rptadv_media_step {
                kind: EOF,
                sample_rate_hz: 0,
                samples: 0,
            },
        ]
        .into_iter();
        let mut stream = context
            .open(|out| {
                // SAFETY: the output slot and event iterator outlive the open call.
                unsafe { *out = std::ptr::from_mut(&mut events).cast() };
                0
            })
            .unwrap();
        stream.await_format(&control).unwrap();
        assert_eq!(stream.rate, Some(48_000));
        if (kind, sample_rate_hz, samples) == (SAMPLES, 0, 1) {
            assert_eq!(stream.blocking_read(&mut block, &control), Ok(1));
            assert_eq!(block, [0.5]);
            assert_eq!(stream.blocking_read(&mut block, &control), Ok(0));
            assert_eq!(stream.blocking_read(&mut block, &control), Ok(0));
        } else {
            assert_eq!(
                stream.blocking_read(&mut block, &control),
                Err(MediaError::InvalidOutput)
            );
        }
    }
}

#[test]
fn malformed_and_failed_outputs_release_handles_once_and_keep_error_meaning() {
    static RELEASES: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn close(handle: *mut c_void) {
        assert_eq!(handle as usize, 1);
        RELEASES.fetch_add(1, Ordering::Relaxed);
    }
    unsafe extern "C" fn eof(
        _: *mut c_void,
        _: *const ffi::rptadv_media_cancellation,
        _: *mut f32,
        _: usize,
        event: *mut ffi::rptadv_media_step,
    ) -> i32 {
        unsafe {
            *event = ffi::rptadv_media_step {
                kind: 3,
                sample_rate_hz: 0,
                samples: 0,
            }
        };
        0
    }
    unsafe extern "C" fn bad_count(
        _: *mut c_void,
        _: *const ffi::rptadv_media_cancellation,
        _: *mut f32,
        capacity: usize,
        event: *mut ffi::rptadv_media_step,
    ) -> i32 {
        unsafe {
            *event = ffi::rptadv_media_step {
                kind: 2,
                sample_rate_hz: 0,
                samples: capacity + 1,
            }
        };
        0
    }
    unsafe extern "C" fn failed_read(
        _: *mut c_void,
        _: *const ffi::rptadv_media_cancellation,
        _: *mut f32,
        _: usize,
        _: *mut ffi::rptadv_media_step,
    ) -> i32 {
        -4
    }
    unsafe extern "C" fn destroy(_: *mut c_void) {}
    let mut context = Arc::new(Context {
        pcm: Default::default(),
        handle: NonNull::new(std::ptr::dangling_mut::<c_void>()).unwrap(),
        destroy,
        step_stream: eof,
        close_stream: close,
        open_file: None,
        fixture_prompts: false,
        open_speech: None,
    });
    let token = Cancellation::default();
    for (code, expected) in [
        (-1, MediaError::InvalidRequest),
        (-2, MediaError::Unavailable),
        (-3, MediaError::Io),
        (-4, MediaError::ProcessFailed),
        (-5, MediaError::TimedOut),
        (-6, MediaError::Cancelled),
        (-7, MediaError::InvalidOutput),
        (-99, MediaError::IncompatibleAdapter),
        (0, MediaError::InvalidOutput),
    ] {
        assert_eq!(
            context.collect_stream(&token, |output| {
                unsafe {
                    *output = std::ptr::dangling_mut::<c_void>();
                }
                code
            }),
            Err(expected)
        );
    }
    assert_eq!(RELEASES.load(Ordering::Relaxed), 9);
    assert_eq!(
        context.collect_stream(&token, |_| 0),
        Err(MediaError::InvalidOutput)
    );
    assert_eq!(
        context.collect_stream(&token, |output| {
            unsafe {
                *output = std::ptr::dangling_mut::<c_void>();
            }
            0
        }),
        Err(MediaError::InvalidOutput)
    );
    assert_eq!(RELEASES.load(Ordering::Relaxed), 10);
    assert_eq!(
        context.collect_stream(&token, |output| {
            unsafe {
                *output = std::ptr::dangling_mut::<c_void>();
            }
            0
        }),
        Err(MediaError::InvalidOutput)
    );
    Arc::get_mut(&mut context).unwrap().step_stream = bad_count;
    assert_eq!(
        context.collect_stream(&token, |output| {
            unsafe {
                *output = std::ptr::dangling_mut::<c_void>();
            }
            0
        }),
        Err(MediaError::InvalidOutput)
    );
    for (rate, source) in [
        (0, vec![0.0]),
        (48000, vec![]),
        (48000, vec![f32::NAN]),
        (48000, vec![1.1]),
    ] {
        assert_eq!(
            native(rate, &source, &token),
            Err(MediaError::InvalidOutput)
        );
    }
    assert_eq!(RELEASES.load(Ordering::Relaxed), 12);
    Arc::get_mut(&mut context).unwrap().step_stream = failed_read;
    assert_eq!(
        context.collect_stream(&token, |output| {
            unsafe {
                *output = std::ptr::dangling_mut::<c_void>();
            }
            0
        }),
        Err(MediaError::ProcessFailed)
    );
    assert_eq!(RELEASES.load(Ordering::Relaxed), 13);
}

#[test]
fn descriptor_file_decode_uses_host_reaper_and_retains_no_temporary_files() {
    static ACQUIRED: AtomicUsize = AtomicUsize::new(0);
    static RELEASED: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn acquire_reaper() {
        ACQUIRED.fetch_add(1, Ordering::Relaxed);
    }
    extern "C" fn release_reaper() {
        RELEASED.fetch_add(1, Ordering::Relaxed);
    }

    let directory =
        std::env::temp_dir().join(format!("rptadv-native-media-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let path = directory.join("source.wav");
    let mut wave = Vec::from(*b"RIFF\x5e\x11\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x22\x56\0\0\x44\xac\0\0\x02\0\x10\0data\x3a\x11\0\0");
    for _ in 0..2205 {
        wave.extend_from_slice(&1000_i16.to_le_bytes());
    }
    fs::write(&path, wave).unwrap();
    // SAFETY: the linked descriptors and these callbacks outlive the adapter.
    let adapter = unsafe {
        NativeMediaPreparer::from_descriptors(
            rptadv_file_adapter_descriptor().cast(),
            rptadv_speech_adapter_descriptor().cast(),
            Path::new("ffmpeg"),
            Path::new("missing-piper"),
            30000,
            (acquire_reaper, release_reaper),
        )
    }
    .unwrap();
    let token = Cancellation::default();
    let audio = adapter
        .file(&FileRequest {
            path: &path,
            cancellation: &token,
        })
        .unwrap();
    assert_eq!(audio.samples().len(), 4800);
    assert!((audio.samples()[2400] - 0.030517578).abs() < 0.0001);
    assert_eq!(ACQUIRED.load(Ordering::Relaxed), 1);
    assert_eq!(RELEASED.load(Ordering::Relaxed), 1);
    assert_eq!(
        adapter.speech(&SpeechRequest {
            text: "hello",
            model: &path,
            speed_percent: 100,
            level_db: 0,
            cancellation: &token
        }),
        Err(MediaError::Unavailable)
    );
    assert_eq!(ACQUIRED.load(Ordering::Relaxed), 1);
    assert_eq!(RELEASED.load(Ordering::Relaxed), 1);
    token.cancel();
    assert_eq!(
        adapter.file(&FileRequest {
            path: &path,
            cancellation: &token
        }),
        Err(MediaError::Cancelled)
    );
    drop(adapter);
    fs::remove_file(path).unwrap();
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
    fs::remove_dir(directory).unwrap();
}

pub(super) struct Scratch(pub(super) std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "linux")]
impl Scratch {
    pub(super) fn private() -> Self {
        use std::os::unix::fs::DirBuilderExt;

        let path = std::env::temp_dir().join(format!("rpt-m-{}", uuid::Uuid::new_v4().simple()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

#[cfg(target_os = "linux")]
#[test]
fn managed_voice_keys_require_the_committed_unchanged_pair() {
    use super::voice_identity::{ManagedPair, voice_key};
    use rptadv_peer_support::working_files::{
        WorkingFiles,
        transaction::{VOICE_DIRECTORY, VOICE_MODEL, new_identity},
    };

    let root = Scratch::private();
    let store = WorkingFiles::provision(&root.0, new_identity().unwrap()).unwrap();
    let lease = store.provisioning_writer_lease().unwrap();
    let guard = store.try_edit().unwrap();
    let id = new_identity().unwrap();
    let directory = root.0.join(VOICE_DIRECTORY).join(id.to_string());
    let model = directory.join(VOICE_MODEL);
    let config = br#"{"audio":{"sample_rate":16000}}"#;
    guard.create_voice(lease, id, b"name", config).unwrap();
    assert!(guard.append_voice(lease, id, 0, 6, b"abcdef").unwrap());
    let draft = guard.open_voice_draft(lease, id, 6).unwrap();
    let pair = ManagedPair::pin(&draft).unwrap();
    let pending = voice_key(&model);
    // Both JSON names still exist until the storage transaction commits.
    assert!(pair.keys(&model).is_none());
    guard.commit_voice(lease, draft).unwrap();
    let committed = voice_key(&model);
    assert_ne!(pending, committed);
    assert_eq!(pair.keys(&model), Some((pending, committed)));

    // A same-length sidecar edit must invalidate the pin even on coarse clocks.
    let sidecar = directory.join("voice.onnx.json");
    fs::write(&sidecar, br#"{"audio":{"sample_rate":22050}}"#).unwrap();
    fs::File::open(sidecar)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    assert!(pair.keys(&model).is_none());

    fs::write(&model, b"abc").unwrap();
    assert!(pair.keys(&model).is_none());
}

#[cfg(target_os = "linux")]
pub(super) const WAVE: &str = "UklGRoQAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YWAAAAAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADAAMAAwADA=";

#[test]
#[cfg(target_os = "linux")]
fn uploaded_sound_can_retry_after_process_descriptor_exhaustion() {
    use rpt_advanced_core::media::UploadedSound;

    const CHILD: &str = "RPTADV_TEST_UPLOAD_FD_LIMIT";
    const CASE: &str = "media::tests::uploaded_sound_can_retry_after_process_descriptor_exhaustion";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--test-threads=1"])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    let upload = UploadedSound::from_base64(WAVE).unwrap();
    let mut original = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the isolated child owns its descriptor limits and a valid rlimit value.
    let reported = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut original) };
    assert_eq!(reported, 0);
    let limited = libc::rlimit {
        rlim_cur: 0,
        ..original
    };
    // SAFETY: change only the child's soft limit, then restore it before assertions.
    let applied = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limited) };
    assert_eq!(applied, 0);
    let result = super::upload::with_path(&upload, |_| Ok(()));
    // SAFETY: the original soft limit still fits within the unchanged hard limit.
    let restored = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &original) };
    assert_eq!(restored, 0);
    assert_eq!(result, Err(MediaError::Io));
    let uploaded =
        super::upload::with_path(&upload, |path| fs::read(path).map_err(|_| MediaError::Io));
    assert_eq!(uploaded.unwrap(), upload.bytes());
}

#[cfg(target_os = "linux")]
fn upload_adapter(decoder: &Path) -> NativeMediaPreparer {
    // SAFETY: the linked descriptors and this test's reaper code outlive the adapter.
    unsafe {
        NativeMediaPreparer::from_descriptors(
            rptadv_file_adapter_descriptor().cast(),
            rptadv_speech_adapter_descriptor().cast(),
            decoder,
            Path::new("missing-piper"),
            30_000,
            (no_reaper, no_reaper),
        )
    }
    .unwrap()
}

#[test]
#[cfg(target_os = "linux")]
fn upload_validation_distinguishes_worker_outage_from_invalid_content_and_reuses_bytes() {
    use crate::fixture::station::{LOCAL, SITE, prepare};
    use crate::lifecycle::tests::{fixture_engine_with_media, fixture_stop};
    use crate::{fixture, lifecycle::SKIP_TICKER_THREAD};
    use rpt_advanced_core::{
        config::{ConfigError, resources::candidate::ResourceKind},
        runtime::RuntimeError,
    };
    use rptadv_media_ipc::{Audio, Channel, Input, admit, reply};
    use serde_json::json;
    use std::{sync::mpsc, time::Duration};
    use tokio::{net::UnixListener, time::timeout};

    let _serial = fixture::LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(fixture_stop(), 0);
    let (admitted, blocked) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let path = std::env::temp_dir().join(format!("rpt-up-{}", uuid::Uuid::new_v4().simple()));
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    // SAFETY: geteuid only reads this process's credentials.
    let uid = unsafe { libc::geteuid() };
    let worker = move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = UnixListener::from_std(listener).unwrap();
            for status in ["busy", "failed", "ready"] {
                let (stream, _) = timeout(Duration::from_secs(3), listener.accept())
                    .await
                    .ok()?
                    .unwrap();
                let mut channel = Channel::negotiate(stream, uid).await.unwrap();
                let (grant, input) = admit(&mut channel, uuid::Uuid::new_v4()).await.unwrap();
                assert!(matches!(input, Input::File(_, true)));
                if status == "failed" {
                    admitted.send(()).ok()?;
                    wait.recv_timeout(Duration::from_secs(3)).ok()?;
                }
                let audio = (status == "ready").then(|| Audio::prepare(8000, &[0.25; 48]).unwrap());
                reply(&mut channel, grant, status, audio).await.unwrap();
            }
            Some(())
        })
    };
    let adapter = upload_adapter(Path::new("ffmpeg")).with_ordinary_file_peer(OrdinaryFilePeer {
        path: path.clone(),
        uid,
        pid: i32::try_from(std::process::id()).unwrap(),
        source_rate: Default::default(),
    });
    let clip = |name| {
        prepare(
            &[],
            &[(
                SITE,
                ResourceKind::Announcement,
                "native-clip",
                json!({"name":name,"file_contents":WAVE}),
            )],
        )
    };
    let accepted = clip("Accepted");
    let renamed = clip("Renamed");
    let validate = || adapter.validate_message_uploads(accepted.runtime(), None);
    let current = prepare(
        &[(LOCAL, "1000", json!({}))],
        &[(
            LOCAL,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    let incumbent = Arc::clone(current.runtime());
    SKIP_TICKER_THREAD.store(true, Ordering::Release);
    // SAFETY: the linked fixture descriptors and callbacks outlive fixture_stop.
    let engine = unsafe {
        fixture_engine_with_media(
            current,
            fixture::host_descriptor(),
            fixture::control_descriptor(),
            None,
            None,
            Some(adapter.clone()),
        )
    }
    .unwrap();
    let revision = engine.fixture_revision();
    let candidate = Arc::clone(accepted.runtime());
    let stage = || engine.prepare_radio_plans(Arc::clone(&candidate)).map(drop);
    let worker = std::thread::spawn(worker);
    let busy = stage();
    let (progress, invalid) = std::thread::scope(|scope| {
        let pending = scope.spawn(stage);
        // The peer withholds its terminal reply until the ordinary station tick
        // has run. Validation may retain its reservation but never the host lock.
        let progress = blocked.recv_timeout(Duration::from_secs(3)).is_ok()
            && engine.fixture_schedule_tick().is_ok()
            && matches!(
                engine.prepare_radio_plans(Arc::clone(&incumbent)),
                Err(RuntimeError::Busy)
            );
        let resumed = resume.send(()).is_ok();
        (progress && resumed, pending.join().unwrap())
    });
    let unchanged = engine.run(move |host| host.runtime.check_station_confirmation(&incumbent));
    let retained = engine.fixture_revision();
    let ready = stage();
    assert_eq!(fixture_stop(), 0);
    let served = worker.join().unwrap();
    fs::remove_file(&path).unwrap();
    assert!(progress, "tick stalled or upload ticket lost");
    unchanged.unwrap();
    assert_eq!(retained, revision);
    assert!(matches!(busy, Err(RuntimeError::Preparation)));
    assert!(matches!(
        invalid,
        Err(RuntimeError::Config(ConfigError::Structure { ref section, ref message }))
            if section == "message" && message == "invalid uploaded sound"
    ));
    ready.unwrap();
    assert_eq!(served, Some(()));
    adapter
        .validate_message_uploads(renamed.runtime(), Some(accepted.runtime()))
        .unwrap();
    assert!(matches!(validate(), Err(RuntimeError::Preparation)));
}

#[test]
#[cfg(target_os = "linux")]
fn uploaded_sound_decodes_and_plays_through_the_native_file_provider() {
    use crate::fixture::station::{SITE, prepare};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use rpt_advanced_core::{
        audio::PcmRead,
        config::resources::candidate::ResourceKind,
        media::{MediaSource, UploadedSound},
        runtime::{NativeMediaPreparer as _, RuntimeError},
    };
    use serde_json::json;
    let adapter = upload_adapter(Path::new("ffmpeg"));
    let upload = UploadedSound::from_base64(WAVE).unwrap();
    let configuration = |name| {
        prepare(
            &[],
            &[(
                SITE,
                ResourceKind::Announcement,
                "native-clip",
                json!({"name": name, "file_contents": WAVE}),
            )],
        )
    };
    let accepted = configuration("Accepted clip");
    let renamed = configuration("Renamed clip");
    adapter
        .validate_fixture_uploads(accepted.runtime(), None)
        .unwrap();

    // A misconfigured decoder is reported when a new selection needs its
    // bytes checked. The already validated audio survives metadata-only edits.
    let unavailable = upload_adapter(Path::new("/dev/null/ffmpeg"));
    assert_eq!(
        unavailable.validate_uploaded_sound(&upload),
        Err(MediaError::Io)
    );
    assert_eq!(
        unavailable.validate_fixture_uploads(renamed.runtime(), None),
        Err(RuntimeError::Preparation)
    );
    unavailable
        .validate_fixture_uploads(renamed.runtime(), Some(accepted.runtime()))
        .unwrap();
    adapter
        .validate_fixture_uploads(renamed.runtime(), None)
        .unwrap();
    let corrupt = UploadedSound::from_base64("ZkxhQ2ludmFsaWQgYXVkaW8=").unwrap();
    assert!(adapter.validate_uploaded_sound(&corrupt).is_err());
    // The encoded FLAC fits the upload limit. Admission counts the decoded source samples.
    for (count, expected) in [(960_000, Ok(())), (960_001, Err(MediaError::InvalidOutput))] {
        let encoded = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono",
            ])
            .arg("-af")
            .arg(format!("atrim=end_sample={count}"))
            .args(["-c:a", "flac", "-f", "flac", "pipe:1"])
            .output()
            .unwrap();
        assert!(encoded.status.success(), "failed to encode {count} samples");
        let bounded = UploadedSound::from_base64(&STANDARD.encode(encoded.stdout)).unwrap();
        assert_eq!(
            adapter.validate_uploaded_sound(&bounded),
            expected,
            "{count} samples"
        );
    }
    let mut station = adapter.station("upload-fixture", 1).unwrap();
    let mut audio = station
        .register(MediaSource {
            upload: Some(upload),
            ..Default::default()
        })
        .unwrap();
    station.start().unwrap();
    audio.start();
    let mut output = [0.0; 48];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match audio.render(&mut output) {
            PcmRead::Samples(count) | PcmRead::FinalSamples(count) => {
                assert!(output[..count].iter().any(|sample| sample.abs() > 0.01));
                break;
            }
            PcmRead::Pending if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            result => panic!("uploaded sound did not render: {result:?}"),
        }
    }
}

// Exercises actual provider pipes using the repository's deterministic speech dispatcher executable.
mod pending_provider {
    use super::*;
    use rpt_advanced_core::{
        audio::{PcmRead, PcmStreamReader},
        media::{MediaSource, SpeechSource, ToneSource},
        runtime::NativeMediaPreparer as _,
    };
    use std::{
        path::PathBuf,
        process::Command,
        sync::atomic::AtomicBool,
        thread,
        time::{Duration, Instant},
    };

    fn setup(
        name: &str,
        reaper: (unsafe extern "C" fn(), unsafe extern "C" fn()),
    ) -> (Scratch, Box<dyn StationMediaSession>, PathBuf) {
        let directory = std::env::temp_dir().join(format!("rptadv-{name}-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let scratch = Scratch(directory);
        let program = scratch.0.join("speech-helper-fixture");
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../media-support/tests/fixtures/piper.rs");
        assert!(
            Command::new("rustc")
                .arg("--edition=2024")
                .arg(source)
                .arg("-o")
                .arg(&program)
                .status()
                .unwrap()
                .success()
        );
        let model = scratch.0.join("001.000000.helper");
        fs::write(&model, b"fixture model").unwrap();
        fs::write(
            model.with_file_name("001.000000.helper.json"),
            br#"{"audio":{"sample_rate":22050}}"#,
        )
        .unwrap();
        // SAFETY: linked descriptors and both test callback functions live for the process.
        let preparer = unsafe {
            NativeMediaPreparer::from_descriptors(
                rptadv_file_adapter_descriptor().cast(),
                rptadv_speech_adapter_descriptor().cast(),
                Path::new("unused-ffmpeg"),
                &program,
                15_000,
                reaper,
            )
        }
        .unwrap();
        let mut station = preparer.station("1000", 1).unwrap();
        station.start().unwrap();
        (scratch, station, model)
    }

    fn speech(model: &Path, text: String) -> MediaSource {
        MediaSource {
            speech: Some(SpeechSource {
                text,
                model: model.to_owned(),
                speed_percent: 100,
                level_db: 0,
            }),
            ..MediaSource::default()
        }
    }

    fn await_condition(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        false
    }

    fn begin_waiting(
        station: &mut dyn StationMediaSession,
        model: &Path,
        path: &Path,
    ) -> (Box<dyn PcmStreamReader>, u32) {
        let mut first = station
            .register_once(speech(model, format!("wait={}", path.display())))
            .unwrap();
        first.start();
        let read_pid = || fs::read_to_string(path).ok()?.parse::<u32>().ok();
        assert!(
            await_condition(Duration::from_secs(3), || read_pid().is_some()),
            "Speech fixture never confirmed consuming the request"
        );
        let pid = read_pid().unwrap();
        assert!(Path::new("/proc").join(pid.to_string()).is_dir());
        assert_eq!(first.render(&mut [0.0; 16]), PcmRead::Pending);
        (first, pid)
    }

    fn hear(reader: &mut dyn PcmStreamReader, speech_pcm: bool) -> bool {
        let mut out = [0.0; 16];
        await_condition(Duration::from_secs(1), || match reader.render(&mut out) {
            PcmRead::Samples(n) | PcmRead::FinalSamples(n) => out[..n].iter().any(|s| {
                if speech_pcm {
                    (*s - 0.03051758).abs() < 0.001
                } else {
                    s.abs() > 0.02
                }
            }),
            PcmRead::Pending => false,
            s => panic!("unexpected stream state before audibility: {s:?}"),
        })
    }

    fn finish(reader: &mut dyn PcmStreamReader) -> bool {
        let mut out = [0.0; 128];
        await_condition(Duration::from_secs(3), || match reader.render(&mut out) {
            PcmRead::Finished => true,
            PcmRead::Failed => panic!("independent stream failed"),
            _ => false,
        })
    }

    #[test]
    fn waiting_speech_helper_allows_an_independent_speech_stream_to_play() {
        static ACQUIRES: AtomicUsize = AtomicUsize::new(0);
        static RELEASES: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn acquire() {
            ACQUIRES.fetch_add(1, Ordering::Relaxed);
        }
        extern "C" fn release() {
            RELEASES.fetch_add(1, Ordering::Relaxed);
        }

        let (dir, mut station, model) = setup("pending-speech", (acquire, release));
        let (mut first, pid) = begin_waiting(station.as_mut(), &model, &dir.0.join("waiting.pid"));
        let mut second = station
            .register_once(speech(&model, "Identifier; $(not a command)\n".into()))
            .unwrap();
        second.start();
        let concurrent = hear(second.as_mut(), true);
        first.cancel();
        drop(first);
        let valid = concurrent || hear(second.as_mut(), true);
        let finished = finish(second.as_mut());
        drop(second);
        drop(station);
        let reaped = !Path::new("/proc").join(pid.to_string()).exists();
        let balanced =
            ACQUIRES.load(Ordering::Relaxed) == 2 && RELEASES.load(Ordering::Relaxed) == 2;
        assert!(
            valid && finished && reaped && balanced,
            "independent PCM and both owners must finish"
        );
        eprintln!(
            "PENDING_SPEECH waiting_input=true concurrent_pcm={concurrent} second_valid=true first_reaped=true balanced=true"
        );
        assert!(
            concurrent,
            "waiting helper output must not delay an independent speech stream"
        );
    }

    #[test]
    fn cancelled_speech_helper_cleanup_allows_an_independent_station_prompt_to_play() {
        static ENTERED: AtomicBool = AtomicBool::new(false);
        static RESUME: AtomicBool = AtomicBool::new(false);
        static BALANCED: AtomicBool = AtomicBool::new(false);
        extern "C" fn acquire() {}
        extern "C" fn release() {
            ENTERED.store(true, Ordering::Release);
            let _ = await_condition(Duration::from_secs(5), || RESUME.load(Ordering::Acquire));
            BALANCED.store(true, Ordering::Release);
        }

        let (dir, mut station, model) = setup("pending-cleanup", (acquire, release));
        let (mut first, pid) = begin_waiting(station.as_mut(), &model, &dir.0.join("waiting.pid"));
        first.cancel();
        drop(first);
        assert!(
            await_condition(Duration::from_secs(2), || ENTERED.load(Ordering::Acquire)),
            "owned child release callback must enter"
        );
        let reaped = !Path::new("/proc").join(pid.to_string()).exists();
        let mut second = station
            .register_once(MediaSource {
                tone: Some(ToneSource {
                    sequence: "500/100".into(),
                    level_db: -6,
                }),
                ..MediaSource::default()
            })
            .unwrap();
        second.start();
        let concurrent = hear(second.as_mut(), false) && !BALANCED.load(Ordering::Acquire);
        RESUME.store(true, Ordering::Release);
        let valid = concurrent || hear(second.as_mut(), false);
        let finished = finish(second.as_mut());
        drop(second);
        drop(station);
        assert!(
            reaped && valid && finished && BALANCED.load(Ordering::Acquire),
            "cancelled child and independent prompt must retire"
        );
        eprintln!(
            "PENDING_CLEANUP first_reaped=true concurrent_pcm={concurrent} second_valid=true release_finished=true"
        );
        assert!(
            concurrent,
            "releasing a cancelled child must not delay an independent ready prompt"
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn recorded_announcement_decodes_through_the_native_file_provider() {
    let directory = std::env::temp_dir().join(format!(
        "rptadv-announcement-media-{}",
        rptadv_peer_support::working_files::transaction::new_identity().unwrap()
    ));
    fs::create_dir(&directory).unwrap();
    let path = directory.join("announcement.opus");
    let tone = |frame: usize| (frame as f32 * std::f32::consts::FRAC_PI_4).sin();
    let source: Vec<_> = (0..48_001).map(|frame| tone(frame) * 0.125).collect();
    let encoded = crate::voice_storage::encode_clip(48_000, &source).unwrap();
    crate::voice_storage::publish_recording(&directory, &path, &encoded).unwrap();
    extern "C" fn no_reaper() {}
    // SAFETY: the linked file and speech descriptors live for the process lifetime.
    let adapter = unsafe {
        NativeMediaPreparer::from_descriptors(
            rptadv_file_adapter_descriptor().cast(),
            rptadv_speech_adapter_descriptor().cast(),
            Path::new("ffmpeg"),
            Path::new("missing-piper"),
            30_000,
            (no_reaper, no_reaper),
        )
    }
    .unwrap();
    let result = adapter.file(&FileRequest {
        path: &path,
        cancellation: &Cancellation::default(),
    });
    fs::remove_file(path).unwrap();
    fs::remove_dir(directory).unwrap();

    let audio = result.unwrap();
    assert_eq!(audio.sample_rate_hz(), 48_000);
    assert_eq!(audio.samples().len(), source.len());
    assert!(
        audio
            .samples()
            .iter()
            .all(|value| value.is_finite() && value.abs() <= 1.0)
    );
    // Measure the 6 kHz tone away from the encoder's startup and tail.
    let stable = &audio.samples()[4_800..43_200];
    let amplitude = stable
        .iter()
        .enumerate()
        .map(|(frame, sample)| tone(frame) * sample)
        .sum::<f32>()
        * 2.0
        / stable.len() as f32;
    assert!((0.10..0.15).contains(&amplitude), "amplitude {amplitude}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires an isolated installed paired-systemd media companion fixture"]
async fn installed_upload_uses_authenticated_media_service() {
    use rpt_advanced_core::media::UploadedSound;
    use std::time::Duration;

    let upload = UploadedSound::from_base64(WAVE).unwrap();
    let (rate, samples) = super::upload::prepare(
        None,
        rptadv_media_ipc::Identity::new(),
        &upload,
        Duration::from_secs(5),
    )
    .await
    .expect("installed media service must accept an authenticated upload")
    .expect("valid authored WAV must be decoded");
    assert!(rate > 0 && !samples.is_empty());
    assert!(
        samples
            .iter()
            .all(|sample| sample.is_finite() && sample.abs() <= 1.0)
    );
    assert!(samples.iter().any(|sample| sample.abs() > 0.001));
}

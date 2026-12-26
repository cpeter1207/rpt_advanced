use super::{MediaError, checked_speech, yield_visit};
use std::{
    cell::Cell,
    future::Future,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Waker},
};
use tokio::sync::watch;

#[test]
fn reacknowledging_the_same_voice_cannot_resume_pending_speech() {
    let voice = Arc::<str>::from("voices/main.onnx");
    let (publish, ack) = watch::channel(Some(Arc::clone(&voice)));
    let resumed = Cell::new(false);
    let request = async {
        yield_visit().await;
        resumed.set(true);
        Ok(Some(()))
    };
    let mut attempt = pin!(checked_speech(
        || true,
        || matches!(ack.has_changed(), Ok(false)),
        request,
    ));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(attempt.as_mut().poll(&mut cx).is_pending());
    publish.send_replace(None);
    publish.send_replace(Some(voice));
    let result = attempt.as_mut().poll(&mut cx);
    assert!(
        !resumed.get(),
        "the original request was polled after withdrawal"
    );
    assert_eq!(result, Poll::Ready(Err(MediaError::Cancelled)));
}

#[test]
fn pending_speech_requires_the_original_permit_through_completion() {
    let mut cx = Context::from_waker(Waker::noop());
    for withdraw in [false, true] {
        let current = Cell::new(true);
        let request = async {
            yield_visit().await;
            current.set(!withdraw);
            Ok(Some(16_000))
        };
        let mut attempt = pin!(checked_speech(|| true, || current.get(), request));
        assert!(attempt.as_mut().poll(&mut cx).is_pending());
        let expected = if withdraw {
            Err(MediaError::Cancelled)
        } else {
            Ok(16_000)
        };
        assert_eq!(attempt.as_mut().poll(&mut cx), Poll::Ready(expected));
    }
}

#[tokio::test]
async fn retired_station_rejects_speech_before_checking_the_permit_or_polling() {
    let result = checked_speech::<()>(
        || false,
        || panic!("checked a permit for a retired station"),
        async { panic!("polled a retired request") },
    )
    .await;
    assert_eq!(result, Err(MediaError::Cancelled));
}

#[test]
fn cancelled_ordinary_file_never_starts_a_new_source() {
    use super::{JobControl, Lifecycle, Route};
    use crate::{
        fixture::station::{LOCAL, prepare},
        media::speech_control::Publisher,
    };
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = crate::host::tests::prewarm_station(prepare(
        &[(LOCAL, "1000", json!({}))],
        &[(
            LOCAL,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    ));
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let owner = host
        .runtime
        .confirm_station_replacements_with_media(&configuration)
        .unwrap()
        .next()
        .unwrap()
        .clone();
    let route = Arc::new(Route::new(owner, 1000, Publisher::default().client()));
    let life = Lifecycle::new().unwrap();
    let control = Arc::new(JobControl::default());
    let stopping = Arc::new(AtomicBool::new(false));
    let generation = 1;
    control.requested.store(generation + 1, Ordering::Release);
    let missing = std::env::temp_dir().join(format!("rpt-missing-{}", uuid::Uuid::new_v4()));
    assert!(!missing.exists());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        assert!(matches!(
            route
                .open(&missing, &control, &stopping, generation, &life)
                .await,
            Err(MediaError::Cancelled)
        ));

        // With a current generation, a missing local file is a source failure,
        // not a cancellation; neither path needs a worker socket.
        control.requested.store(generation, Ordering::Release);
        assert!(matches!(
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                route.open(&missing, &control, &stopping, generation, &life),
            )
            .await
            .expect("missing local file did not complete"),
            Err(MediaError::Io)
        ));

        // A cancellation after normal queue admission must also retire the
        // opening ticket before another source can be accepted.
        let ticket = life
            .submit(super::lifecycle::Request {
                input: super::lifecycle::Input::OrdinaryFile(missing.clone()),
                control: Arc::clone(&control),
                station: Arc::clone(&stopping),
                generation,
            })
            .unwrap();
        control.requested.store(generation + 1, Ordering::Release);
        let cancel = super::Cancellation {
            control: &control,
            stopping: &stopping,
            generation,
        };
        assert!(matches!(
            route.await_file(&cancel, ticket).await,
            Err(MediaError::Cancelled)
        ));
    });
    drop(route);
    drop(life);
    assert!(host.fixture_stop(20));
}

#[test]
fn completed_speech_is_discarded_when_the_voice_is_withdrawn() {
    use super::received_speech;
    use crate::{
        fixture::station::{LOCAL, prepare},
        media::speech_control::{ConfirmedSet, Publisher},
    };
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::json;
    use std::path::Path;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = crate::host::tests::prewarm_station(prepare(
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
                json!({"speech":{"voice":"voice.onnx","timing":{"speed_percent":100}}}),
            ),
        ],
    ));
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let owner = host
        .runtime
        .confirm_station_replacements_with_media(&configuration)
        .unwrap()
        .next()
        .unwrap()
        .clone();
    let set = ConfirmedSet::capture(std::iter::once(&owner), configuration).unwrap();
    let _bindings = set.bindings().unwrap();
    let publisher = Publisher::default();
    publisher.publish(Some(Arc::clone(&set)));
    publisher.acknowledge_for_test(Some(set));
    let voice = Path::new("voice.onnx");
    let permit = publisher.permit_for_test(&owner, voice).unwrap();
    let pcm = || rptadv_media_ipc::Audio::prepare(16_000, &[0.25, -0.25]).unwrap();

    let (audio, permit) = received_speech(pcm(), permit, 2.0).unwrap();
    assert_eq!(audio.sample_rate_hz(), 16_000);
    assert_eq!(audio.samples(), &[0.5, -0.5]);
    assert!(permit.current());

    // The completed clip is valid, but its original voice confirmation is
    // no longer current. Do not publish any of that finished audio.
    let completed = pcm();
    publisher.acknowledge_for_test(None);
    assert!(matches!(
        received_speech(completed, permit, 2.0),
        Err(MediaError::Cancelled)
    ));
    assert!(host.fixture_stop(20));
}

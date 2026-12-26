use super::*;
use crate::{
    fixture::station::{LOCAL, prepare},
    media::text::tests::{SpeechFixture, preparer},
};
use rpt_advanced_core::config::resources::candidate::ResourceKind;
use serde_json::json;

#[test]
fn pending_static_preparation_does_not_merge_distinct_authored_selectors() {
    let mut plan = Plan::default();
    plan.replace(
        ["voices/main.onnx", "voices/./main.onnx"]
            .map(|model| ScopedSpeechPrewarm {
                origins: vec![(LOCAL.parse().unwrap(), -6)],
                source: SpeechSource {
                    text: "Station ready.".into(),
                    model: model.into(),
                    speed_percent: 100,
                    level_db: -6,
                },
            })
            .into(),
    );
    assert_eq!(plan.pending.len(), 2);
}

#[test]
fn unconfirmed_static_work_never_opens_the_local_provider() {
    let provider = Arc::new(SpeechFixture::default());
    let media = preparer(Arc::clone(&provider));
    let (visited, next) = std::sync::mpsc::channel();
    let warm = Prewarm::start_with_priority(media.clone(), move || {
        BEFORE_DISPATCH.set(Some(Box::new(move || {
            BEFORE_DISPATCH.set(Some(Box::new(move || visited.send(()).unwrap())));
        })));
        true
    })
    .unwrap();
    let profile = prepare(
        &[(LOCAL, "1000", json!({}))],
        &[(
            LOCAL,
            ResourceKind::TelemetrySettings,
            "",
            json!({"speech":{"voice":"voice.onnx","timing":{"speed_percent":100}}}),
        )],
    );
    let configuration = Arc::clone(profile.runtime());
    assert!(configuration.scoped_speech_prewarm().len() > 1);
    warm.select(configuration);
    next.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(warm);
    assert!(provider.opened.lock().unwrap().is_empty());
}

pub(crate) struct Offer {
    pub scope: rptadv_media_ipc::OnAirScope,
    pub model: uuid::Uuid,
    pub request: rptadv_media_ipc::Speech,
    pub done: tokio::sync::oneshot::Sender<()>,
}

impl Prewarm {
    pub(crate) fn recording(
        media: NativeMediaPreparer,
    ) -> (Self, std::sync::mpsc::Receiver<Offer>) {
        let (send, receive) = std::sync::mpsc::channel();
        let worker = Self::start_using(
            media,
            || true,
            move |scope, model, request| {
                let send = send.clone();
                async move {
                    let (done, result) = tokio::sync::oneshot::channel();
                    send.send(Offer {
                        scope,
                        model,
                        request,
                        done,
                    })
                    .unwrap();
                    result.await.map_err(std::io::Error::other)?;
                    Ok(None)
                }
            },
        )
        .unwrap();
        (worker, receive)
    }

    // Run the existing cancellable FFI provider fixture as the remote owner.
    // The scheduler sees only the typed job and the one-use completion future.
    pub(in crate::media) fn with_provider_fixture(
        media: NativeMediaPreparer,
        profile: crate::management::PreparedConfiguration,
    ) -> (Self, crate::host::Host, OrdinaryMediaAuthority) {
        let mut host = crate::host::tests::prewarm_station(profile);
        let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
        let owner = host
            .runtime
            .confirm_station_replacements_with_media(&configuration)
            .unwrap()
            .next()
            .unwrap()
            .clone();
        let set =
            ConfirmedSet::capture(std::iter::once(&owner), Arc::clone(&configuration)).unwrap();
        let bindings = set.bindings().unwrap();
        media.speech_selection.publish(Some(Arc::clone(&set)));
        media.speech_selection.acknowledge_for_test(Some(set));
        let provider = media.clone();
        let worker = Self::start_using(
            media,
            || true,
            move |scope, model, request| {
                let voice = bindings
                    .iter()
                    .find(|voice| voice.model == model && voice.port == scope.port)
                    .unwrap()
                    .selector
                    .clone();
                let provider = provider.clone();
                async move {
                    assert!(request.prewarm && !request.literal);
                    if request.valid_from.is_none() && voice == Path::new("scheduler.onnx") {
                        // This provider fixture renders only the timed words for this voice.
                        return Ok(None);
                    }
                    let source = SpeechSource {
                        text: request.text.to_string(),
                        model: voice,
                        speed_percent: request.speed_percent,
                        level_db: request.level_db,
                    };
                    let (channel, closed) = tokio::sync::oneshot::channel::<()>();
                    let result = tokio::task::spawn_blocking(move || {
                        let cancelled = || channel.is_closed();
                        if let Some(start) = request.valid_from {
                            provider.warm_timed_speech(
                                &source,
                                (start, start + 60),
                                provider.speech.pcm.now(),
                                &cancelled,
                            )
                        } else {
                            provider.warm_speech(&source, &cancelled)
                        }
                    })
                    .await
                    .unwrap();
                    drop(closed);
                    result.map_err(|_| std::io::ErrorKind::Interrupted)?;
                    Ok(None)
                }
            },
        )
        .unwrap();
        worker.select(configuration);
        (worker, host, owner)
    }
}

#[tokio::test]
async fn prewarm_accepts_only_a_current_completion_without_pcm() {
    use std::cell::Cell;

    assert_eq!(warm(async { Ok(None) }, || false).await, Ok(()));
    assert_eq!(
        warm(
            async { rptadv_media_ipc::Audio::prepare(16_000, &[0.25]).map(Some) },
            || false
        )
        .await,
        Err(MediaError::InvalidOutput)
    );
    assert_eq!(
        warm(async { Err(std::io::ErrorKind::WouldBlock.into()) }, || {
            false
        })
        .await,
        Err(MediaError::Io)
    );
    let expired = Cell::new(false);
    let during_reply = async {
        expired.set(true);
        Ok(None)
    };
    assert_eq!(
        warm(during_reply, || expired.get()).await,
        Err(MediaError::Cancelled)
    );
    assert_eq!(
        warm(async { panic!("polled withdrawn work") }, || true).await,
        Err(MediaError::Cancelled)
    );
}

#[test]
fn timed_work_uses_its_own_port_and_reack_replays_only_unexpired_work() {
    use crate::fixture::station::{SECOND_LOCAL, SITE};
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let radio = |port: &'static str, name: &str| {
        (
            port,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":name}}),
        )
    };
    let profile = prepare(
        &[(LOCAL, "one", json!({})), (SECOND_LOCAL, "two", json!({}))],
        &[
            radio(LOCAL, "usb"),
            radio(SECOND_LOCAL, "other"),
            (
                SITE,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-3}}),
            ),
            (
                SITE,
                ResourceKind::Message,
                "shared",
                json!({"content":"Station ready."}),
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
    let owner = set.origin(SECOND_LOCAL.parse().unwrap()).unwrap().clone();
    let publisher = &host.media.speech_selection;
    publisher.publish(Some(Arc::clone(&set)));
    let (worker, requests) = Prewarm::recording(host.media.clone());
    worker.observe_clock(90);
    worker.select(configuration);
    worker.schedule(vec![
        (
            owner.clone(),
            SpeechSource {
                text: "Obsolete forecast.".into(),
                model: "retired-voice.onnx".into(),
                speed_percent: 95,
                level_db: -9,
            },
            (119, 121),
        ),
        (
            owner.clone(),
            SpeechSource {
                text: "One minute.".into(),
                model: "voice.onnx".into(),
                speed_percent: 95,
                level_db: -9,
            },
            (120, 121),
        ),
    ]);
    publisher.acknowledge_for_test(Some(Arc::clone(&set)));
    let receive = || requests.recv_timeout(Duration::from_secs(5)).unwrap();
    let first = receive();
    assert_eq!(first.request.valid_from, None);
    assert_eq!(first.scope.port, LOCAL.parse::<uuid::Uuid>().unwrap());
    assert_eq!(first.request.level_db, -3);
    assert_eq!(first.request.text.as_str(), "Station ready.");
    first.done.send(()).unwrap();

    let timed = receive();
    assert_eq!(timed.request.text.as_str(), "One minute.");
    assert_eq!(timed.request.valid_from, Some(120));
    assert_eq!(timed.request.speed_percent, 95);
    assert_eq!(timed.request.level_db, -9);
    assert_eq!(timed.scope.port, owner.port().uuid());
    assert_eq!(timed.scope.catalog, owner.catalog_correlation().unwrap());
    assert_eq!(timed.scope.generation, owner.generation());
    assert_ne!(timed.model, first.model);
    assert!(
        bindings
            .iter()
            .any(|binding| { binding.model == timed.model && binding.port == timed.scope.port })
    );
    worker.observe_clock(121);
    let pending = receive();
    assert!(timed.done.is_closed());
    assert_eq!(pending.request.valid_from, None);

    publisher.acknowledge_for_test(None);
    publisher.acknowledge_for_test(Some(set));
    let replay = receive();
    assert!(pending.done.is_closed());
    assert_eq!(replay.request.text.as_str(), "Station ready.");
    replay.done.send(()).unwrap();
    let after = receive();
    assert_eq!(after.request.valid_from, None);
    assert_ne!(after.request.text.as_str(), "Station ready.");
    drop(worker);
    assert!(after.done.is_closed());
    assert!(host.fixture_stop(20));
}

#[test]
fn acknowledged_voice_withdrawal_skips_static_jobs_but_keeps_other_voice_work() {
    use crate::fixture::station::SITE;
    use rptadv_peer_support::working_files::{
        WorkingFiles,
        immutable::InstallError,
        transaction::{VOICE_DIRECTORY, VOICE_MODEL, new_identity},
    };

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let root = super::super::tests::Scratch::private();
    let store = WorkingFiles::provision(&root.0, new_identity().unwrap()).unwrap();
    let lease = store.provisioning_writer_lease().unwrap();
    let guard = store.try_edit().unwrap();
    let id = new_identity().unwrap();
    let selector = root
        .0
        .join(VOICE_DIRECTORY)
        .join(id.to_string())
        .join(VOICE_MODEL);
    let other = Path::new("weather.onnx");
    guard
        .create_voice(lease, id, b"name", br#"{"audio":{"sample_rate":16000}}"#)
        .unwrap();
    assert!(guard.append_voice(lease, id, 0, 6, b"abcdef").unwrap());
    let draft = guard.open_voice_draft(lease, id, 6).unwrap();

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
                json!({"speech":{"voice":selector}}),
            ),
            (
                LOCAL,
                ResourceKind::Message,
                "weather",
                json!({"content":"Weather report.","speech":{"model":other}}),
            ),
        ],
    );
    let mut host = crate::host::tests::prewarm_station(profile);
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let desired = configuration.scoped_speech_prewarm();
    assert!(desired.iter().any(|item| item.source.model == selector));
    let other_count = desired
        .iter()
        .filter(|item| item.source.model == other)
        .count();
    assert!(other_count > 0);

    let owners = host
        .runtime
        .confirm_station_replacements_with_media(&configuration)
        .unwrap();
    let set = ConfirmedSet::capture(owners, Arc::clone(&configuration)).unwrap();
    let owner = set.origin(LOCAL.parse().unwrap()).unwrap();
    let publisher = host.media.speech_selection.clone();
    publisher.publish(Some(Arc::clone(&set)));
    let bindings = set.bindings().unwrap();
    let other_model = bindings
        .iter()
        .find(|binding| binding.selector == other)
        .unwrap()
        .model;
    publisher.acknowledge_for_test(Some(set.clone()));
    assert!(
        publisher
            .permit_for_test(owner, &selector)
            .unwrap()
            .current()
    );

    // The real upload transaction publishes a selection without the pending
    // model before changing the managed voice on disk. ACK that selection,
    // then start the normal static plan from the still-current configuration.
    let promotions = publisher.promotions();
    let mut promotion = promotions.prepare(&selector, &draft);
    promotion.withdraw();
    publisher.acknowledge_for_test(publisher.selected_for_test());
    assert!(publisher.permit_for_test(owner, &selector).is_none());
    assert!(publisher.permit_for_test(owner, other).unwrap().current());

    let (worker, received) = Prewarm::recording(host.media.clone());
    worker.select(configuration);
    for _ in 0..other_count {
        let request = received.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(request.model, other_model);
        assert_eq!(request.scope.port, owner.port().uuid());
        assert_eq!(request.request.valid_from, None);
        assert!(request.request.prewarm);
        request.done.send(()).unwrap();
    }
    // Allow the worker to visit the remaining static jobs without a job offer.
    assert!(matches!(
        received.recv_timeout(Duration::from_millis(100)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    drop(worker);

    promotion.finish(Err(InstallError::Conflict));
    publisher.acknowledge_for_test(publisher.selected_for_test());
    assert!(
        publisher
            .permit_for_test(owner, &selector)
            .unwrap()
            .current()
    );
    drop(draft);
    assert!(host.fixture_stop(20));
}

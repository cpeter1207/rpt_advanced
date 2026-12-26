use super::*;
use crate::media::speech_control::{ConfirmedSet, may_offer};
use tokio::sync::watch;

#[test]
fn confirmed_voice_offers_require_the_exact_ack_and_live_selector() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let voices = ["voices/main.onnx", "voices/./main.onnx"];
    let prepared = station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (
                LOCAL,
                Kind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            ),
            (
                station::SITE,
                Kind::TelemetrySettings,
                "",
                json!({"speech":{"voice":voices[0]}}),
            ),
            (
                LOCAL,
                Kind::Message,
                "weather",
                json!({"content":"Weather report.","speech":{"model":voices[1]}}),
            ),
        ],
    );
    let mut host =
        Host::fixture_start(prepared, media(), services(), Instant::now(), clock()).unwrap();
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let owners: Vec<_> = host
        .runtime
        .confirm_station_replacements_with_media(&configuration)
        .unwrap()
        .cloned()
        .collect();
    let [owner] = owners.as_slice() else {
        panic!("one confirmed port expected");
    };
    let capture = || ConfirmedSet::capture(owners.iter(), Arc::clone(&configuration)).unwrap();
    let set = capture();
    let bindings = set.bindings().unwrap();
    let scope = rptadv_media_ipc::OnAirScope {
        port: owner.port().uuid(),
        catalog: owner.catalog_correlation().unwrap(),
        generation: owner.generation(),
    };
    assert_eq!(bindings.len(), 2);
    assert_ne!(bindings[0].model, bindings[1].model);
    let (publish, desired) = watch::channel(Some(Arc::clone(&set)));
    let (confirm, ack) = watch::channel(None);
    let offer = |voice: &str| may_offer(&desired, &ack, owner, Path::new(voice));
    assert!(offer(voices[0]).is_none());
    confirm.send_replace(Some(set));
    for voice in voices {
        let binding = bindings
            .iter()
            .find(|row| row.selector.as_os_str() == std::ffi::OsStr::new(voice))
            .unwrap();
        assert_eq!(binding.port, scope.port);
        assert!(!binding.model.is_nil());
        assert_eq!(offer(voice), Some((scope, binding.model)));
    }
    assert!(offer("voices//main.onnx").is_none());

    // Reconfirming the same port and generation still needs this publication's ACK.
    let next = capture();
    assert_eq!(next.bindings().unwrap().len(), 2);
    publish.send_replace(Some(Arc::clone(&next)));
    assert!(offer(voices[1]).is_none());
    confirm.send_replace(Some(Arc::clone(&next)));
    assert!(offer(voices[1]).is_some());
    confirm.send_replace(None);
    assert!(offer(voices[1]).is_none());
    confirm.send_replace(Some(Arc::clone(&next)));
    publish.send_replace(None);
    assert!(offer(voices[1]).is_none());
    publish.send_replace(Some(next));
    assert!(offer(voices[1]).is_some());
    assert!(host.fixture_stop(20));
    assert!(offer(voices[1]).is_none());
}

#[test]
fn linked_text_waiting_in_the_queue_cannot_borrow_a_later_voice_ack() {
    use crate::media::text::tests::{SpeechFixture, preparer};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let provider = Arc::new(SpeechFixture::default());
    let mut host = Host::fixture_start(
        configuration(
            "usb",
            &[(
                Kind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"voice.onnx","level_db":-6}}),
            )],
        ),
        preparer(Arc::clone(&provider)),
        services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let set = ConfirmedSet::capture(
        host.runtime
            .confirm_station_replacements_with_media(&configuration)
            .unwrap(),
        Arc::clone(&configuration),
    )
    .unwrap();
    set.bindings().unwrap();
    let publisher = host.media.speech_selection.clone();
    publisher.publish(Some(Arc::clone(&set)));

    // Hold dispatch until both original admission decisions are irrevocable.
    host.text = TextExecutor::prepare(1, host.media.clone()).unwrap();
    host.text.bind_configuration(Some(&configuration));
    let _source = attach(&mut host, "2000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let destination = attach(&mut host, "3000", LinkAction::Transceive, Mode::TRANSCEIVE);
    let origin = host.peers[0].control.text_origin();
    let send = |host: &mut Host, body: &'static str| {
        host.human_text(
            LOCAL,
            rpt_advanced_core::link::HumanMessage {
                origin: origin.clone(),
                source: "4000".into(),
                represented_source: None,
                audience: rpt_advanced_core::link::TextAudience::Broadcast,
                body: Arc::from(body),
            },
        );
    };
    send(&mut host, "B before ACK");
    publisher.acknowledge_for_test(Some(Arc::clone(&set)));
    send(&mut host, "B before withdrawal");
    publisher.acknowledge_for_test(None);
    publisher.acknowledge_for_test(Some(set));
    assert_eq!(host.text.observation().queued, 2);
    pump_until(&mut host, |_| {
        let sent = destination.lock().unwrap();
        ["M 4000 0 B before ACK", "M 4000 0 B before withdrawal"]
            .iter()
            .all(|expected| sent.texts.iter().any(|body| body == expected.as_bytes()))
    });
    host.text.start().unwrap();
    pump_until(&mut host, |host| {
        host.text.observation().pending == 0 || !provider.opened.lock().unwrap().is_empty()
    });
    assert!(provider.opened.lock().unwrap().is_empty());
    assert_eq!(host.text.observation().failures, 2);
    assert_eq!(host.text.observation().pending, 0);
    assert!(host.fixture_stop(20));
}

pub(super) fn attach_text_fixture(host: &mut Host) {
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let set = ConfirmedSet::capture(
        host.runtime
            .confirm_station_replacements_with_media(&configuration)
            .unwrap(),
        Arc::clone(&configuration),
    )
    .unwrap();
    host.text.use_confirmed_fixture(set);
}

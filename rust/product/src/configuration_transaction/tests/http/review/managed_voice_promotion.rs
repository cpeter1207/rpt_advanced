//! Exercise the real HAL upload and publication fence. The fixture supplies
//! the administrative probe verdict and the ACK, without preparing real audio.
use super::*;
use crate::{
    fixture::station::{LOCAL, SECOND_LOCAL, SITE, prepare},
    media::speech_control::{ConfirmedSet, may_offer},
};
use rpt_advanced_core::config::resources::candidate::ResourceKind;
use tokio::sync::watch;

pub(super) fn run(
    client: &Client<'_>,
    runtime: &RuntimeFixture,
    app: &Coordinator<RuntimeFixture>,
) {
    let catalogue = "/api/v1/speech/voices/";
    let create = |name: &str| {
        let body = json!({"configuration":{
            "name":name, "bytes":6, "model_config":{"audio":{"sample_rate":16000}}
        }});
        let draft = client.send("POST", catalogue, None, Some(&body));
        assert_eq!(draft.code, 201);
        assert_eq!(draft.body["ready"], false);
        draft
    };
    let finish = |voice: &Reply, data: &str| {
        let chunk = json!({"configuration":{"offset":0,"chunk":data}});
        client.edit("PUT", &voice.headers["location"], Some(&chunk))
    };
    let draft = create("Pending model");
    let later = create("Withdrawn during verification");
    let model = draft.body["model"].as_str().unwrap();
    let path = Path::new(model);
    let settings = format!("{SITE_PATH}telemetry/settings/");
    put(client, &settings, json!({"speech":{"voice":model}}));
    assert_eq!(
        client.get(&settings).body["configuration"]["speech"]["voice"],
        model
    );
    assert!(!path.exists());

    // Mirror that managed selector on two confirmed ports. The extra authored
    // spelling points at the same file but is outside this narrow promotion.
    let alias = format!("{}/./voice.onnx", path.parent().unwrap().display());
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
                json!({"speech":{"voice":model}}),
            ),
            (
                LOCAL,
                ResourceKind::Message,
                "alias",
                json!({"content":"Weather.","speech":{"model":alias}}),
            ),
            (
                LOCAL,
                ResourceKind::Message,
                "later",
                json!({"content":"Closing.","speech":{"model":later.body["model"]}}),
            ),
        ],
    );
    let mut host = crate::host::tests::prewarm_station(profile);
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let owners: Vec<_> = host
        .runtime
        .confirm_station_replacements_with_media(&configuration)
        .unwrap()
        .cloned()
        .collect();
    let capture = || ConfirmedSet::capture(owners.iter(), Arc::clone(&configuration)).unwrap();
    let before = capture();
    let old = before.bindings().unwrap();
    assert_eq!(old.len(), 4);
    let publisher = host.media.speech_selection.clone();
    app.install_voice_promotions(publisher.promotions());
    publisher.publish(Some(Arc::clone(&before)));
    publisher.acknowledge_for_test(Some(Arc::clone(&before)));
    let current = || publisher.selected_for_test().unwrap();
    let pending = publisher.permit_for_test(&owners[0], path).unwrap();
    assert_eq!(finish(&create("Rejected"), "ZmFpbGVk").code, 422);
    assert_eq!(finish(&create("Unselected"), "YWJjZGVm").code, 200);
    assert!(Arc::ptr_eq(&before, &current()));

    let paused = |voice: &Reply, during: &mut dyn FnMut()| {
        thread::scope(|scope| {
            let (entered, verifying) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            *runtime.speech_verification_pause.lock().unwrap() = Some((entered, resume));
            let job = scope.spawn(|| finish(voice, "YWJjZGVm"));
            verifying.recv_timeout(Duration::from_secs(10)).unwrap();
            during();
            drop(release);
            job.join().unwrap()
        })
    };
    assert!(pending.current());
    let done = paused(&draft, &mut || {
        assert!(Arc::ptr_eq(&before, &current()));
        assert!(pending.current());
    });
    assert_eq!(done.code, 200);
    assert_eq!(done.body["ready"], true);
    let after = current();
    let fresh = capture().bindings().unwrap();
    let updated = after.bindings().unwrap();
    assert!(
        !Arc::ptr_eq(&before, &after),
        "promotion kept the pending snapshot"
    );
    assert!(!pending.current());
    assert!(publisher.permit_for_test(&owners[0], path).is_none());
    assert_eq!(updated.len(), old.len());
    let (_keep, desired) = watch::channel(Some(Arc::clone(&after)));
    let (confirm, ack) = watch::channel(Some(Arc::clone(&before)));
    for owner in &owners {
        assert!(may_offer(&desired, &ack, owner, path).is_none());
    }
    publisher.acknowledge_for_test(Some(Arc::clone(&after)));
    assert!(!pending.current());
    assert!(
        publisher
            .permit_for_test(&owners[0], path)
            .unwrap()
            .current()
    );
    confirm.send_replace(Some(after));
    for prior in old.iter() {
        let same = |row: &&rptadv_media_ipc::OnAirVoice| {
            row.port == prior.port && row.selector.as_os_str() == prior.selector.as_os_str()
        };
        let next = updated.iter().find(same).unwrap();
        let expected = fresh.iter().find(same).unwrap();
        if prior.selector.as_os_str() == std::ffi::OsStr::new(&alias) {
            assert_ne!(expected.fingerprint, prior.fingerprint);
        }
        if prior.selector.as_os_str() == path.as_os_str() {
            assert_ne!(next.fingerprint, prior.fingerprint);
            assert_eq!(next.fingerprint, expected.fingerprint);
            assert_ne!(next.model, prior.model);
            let owner = owners
                .iter()
                .find(|o| o.port().uuid() == prior.port)
                .unwrap();
            assert_eq!(
                may_offer(&desired, &ack, owner, path).unwrap().1,
                next.model
            );
        } else {
            assert_eq!(next, prior);
        }
    }
    // Stop after the companion has the descriptors but before its verdict.
    // Durable storage can still succeed. The retired host must stay withdrawn.
    let done = paused(&later, &mut || assert!(host.fixture_stop(20)));
    assert_eq!(done.code, 200);
    assert!(publisher.selected_for_test().is_none());
}

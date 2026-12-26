//! Exercise publication around the storage operation without timing sleeps.
use super::*;
use crate::fixture::station::{LOCAL, SITE, prepare};
use rpt_advanced_core::config::resources::candidate::ResourceKind;
use rptadv_peer_support::working_files::immutable::InstallError;
use serde_json::json;
use std::{future::Future, task::Poll};

#[test]
fn commit_withdrawal_precedes_rename_and_never_revives_a_pending_permit() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let selector = Path::new("voices/main.onnx");
    let other = Path::new("voices/weather.onnx");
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
    let owners: Vec<_> = host
        .runtime
        .confirm_station_replacements_with_media(&configuration)
        .unwrap()
        .cloned()
        .collect();
    let [owner] = owners.as_slice() else {
        panic!("one confirmed port")
    };
    let scope = row(owner).unwrap();
    assert_eq!(validate_scope(scope).unwrap(), scope);
    for invalid in [
        OnAirScope {
            port: Uuid::nil(),
            ..scope
        },
        OnAirScope {
            catalog: Uuid::nil(),
            ..scope
        },
        OnAirScope {
            generation: 0,
            ..scope
        },
    ] {
        assert_eq!(validate_scope(invalid).unwrap_err(), ErrorKind::InvalidData);
    }
    let capture = || ConfirmedSet::capture(owners.iter(), Arc::clone(&configuration)).unwrap();
    let publisher = host.media.speech_selection.clone();
    let current = || publisher.selected_for_test().unwrap();
    let ack = || publisher.acknowledge_for_test(Some(current()));
    let offer = |name: &Path| publisher.client().offer(owner, name);
    let promotions = publisher.promotions();
    let initial = capture();
    publisher.publish(Some(Arc::clone(&initial)));
    // A foreground job may arrive before the first control ACK. A withdrawn
    // selection must never revive that wait, even if the same Arc is republished.
    let client = publisher.client();
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut prompt = std::pin::pin!(client.foreground_offer(owner, selector, true));
    assert!(matches!(prompt.as_mut().poll(&mut cx), Poll::Ready(None)));
    let mut retired = std::pin::pin!(client.foreground_offer(owner, selector, false));
    assert!(retired.as_mut().poll(&mut cx).is_pending());
    publisher.publish(None);
    publisher.publish(Some(Arc::clone(&initial)));
    assert!(matches!(retired.as_mut().poll(&mut cx), Poll::Ready(None)));
    let mut waiting = std::pin::pin!(client.foreground_offer(owner, selector, false));
    assert!(waiting.as_mut().poll(&mut cx).is_pending());
    // The first control connection may still be waiting to discover the voice.
    let mut transaction = promotions.select(selector);
    ack();
    let Poll::Ready(Some((_, first_id, first))) = waiting.as_mut().poll(&mut cx) else {
        panic!("the matching ACK must admit the waiting job");
    };
    assert!(first.current());
    let (_, original_id, pending) = offer(selector).unwrap();
    assert_eq!(first_id, original_id);
    // A ready voice still takes precedence over the authored alternative.
    let mut ready = std::pin::pin!(client.foreground_offer(owner, selector, true));
    let Poll::Ready(Some((_, ready_id, confirmed))) = ready.as_mut().poll(&mut cx) else {
        panic!("a confirmed voice must precede the fallback");
    };
    assert_eq!(ready_id, original_id);
    assert!(confirmed.current());
    let (_, weather_id, unrelated) = offer(other).unwrap();
    assert!(unrelated.current());
    assert!(pending.current());

    // Pause at the commit boundary. A reconnected peer may ACK this snapshot.
    transaction.withdraw();
    assert!(!first.current());
    assert!(!confirmed.current());
    assert!(!pending.current());
    // Pending offers share one snapshot revision. Unaffected IDs are
    // reusable after the next ACK, but old permits cannot be reused.
    assert!(!unrelated.current());
    assert!(offer(selector).is_none());
    ack();
    assert!(offer(selector).is_none());
    assert_eq!(offer(other).unwrap().1, weather_id);
    transaction.finish(Err(InstallError::Conflict));
    assert!(offer(selector).is_none());
    ack();
    assert_eq!(offer(selector).unwrap().1, original_id);
    assert!(!unrelated.current());
    assert!(offer(other).unwrap().2.current());
    assert!(!pending.current());
    assert!(!Arc::ptr_eq(&initial, &current()));

    // A successful commit must have pinned the managed pair. Never rediscover
    // bytes at the path after the operation, including when durability is unknown.
    for outcome in [Err(InstallError::DurabilityUnknown), Ok(())] {
        publisher.publish(Some(Arc::clone(&initial)));
        ack();
        let mut transaction = promotions.select(selector);
        transaction.withdraw();
        transaction.finish(outcome);
        ack();
        assert!(offer(selector).is_none());
        assert_eq!(offer(other).unwrap().1, weather_id);
    }
    for replacement in [Some(capture()), None] {
        publisher.publish(Some(Arc::clone(&initial)));
        let mut transaction = promotions.select(selector);
        transaction.withdraw();
        publisher.publish(replacement.clone());
        transaction.finish(Err(InstallError::Conflict));
        match replacement {
            Some(next) => assert!(Arc::ptr_eq(&current(), &next)),
            None => assert!(publisher.selected_for_test().is_none()),
        }
    }

    // A confirmed empty selection is valid, but grants no port. An old ACK
    // must not satisfy the replacement configuration.
    let isolated = Publisher::default();
    let mut client = isolated.client();
    let inactive = Arc::clone(prepare(&[], &[]).runtime());
    let empty = ConfirmedSet::capture(std::iter::empty(), Arc::clone(&inactive)).unwrap();
    isolated.publish(Some(Arc::clone(&empty)));
    isolated.acknowledge_for_test(Some(empty));
    assert!(client.acknowledged(&inactive).is_some());
    assert!(client.acknowledged(&configuration).is_none());
    assert!(client.offer(owner, selector).is_none());

    let selected = capture();
    isolated.publish(Some(Arc::clone(&selected)));
    assert!(client.acknowledged(&configuration).is_none());
    let mut next = std::pin::pin!(client.foreground_offer(owner, selector, false));
    assert!(next.as_mut().poll(&mut cx).is_pending());
    selected.bindings().unwrap();
    isolated.acknowledge_for_test(Some(Arc::clone(&selected)));
    assert!(matches!(next.as_mut().poll(&mut cx), Poll::Ready(Some(_))));
    let (_, _, permit) = client.offer(owner, selector).unwrap();
    let promotions = isolated.promotions();
    let mut pending = promotions.select(selector);
    assert!(permit.current());
    assert!(host.fixture_stop(20));
    assert!(!permit.current());
    assert!(matches!(
        selected.bindings(),
        Err(error) if error.kind() == ErrorKind::Interrupted
    ));
    pending.withdraw();
    pending.finish(Err(InstallError::Conflict));
    assert!(Arc::ptr_eq(
        &selected,
        &isolated.selected_for_test().unwrap()
    ));
    assert!(client.offer(owner, selector).is_none());
}

#[tokio::test]
async fn losing_selection_or_the_cache_parent_clears_the_control_ack() {
    let configuration = Arc::clone(prepare(&[], &[]).runtime());
    let selected = ConfirmedSet::capture(std::iter::empty(), configuration).unwrap();
    let missing = std::env::temp_dir().join(format!("absent-{}", Uuid::new_v4()));
    let socket = missing.join("prepare.sock");
    let mut pump = ControlPump {
        binding: Arc::default(),
        cache: Some(missing.join("speech-cache").into()),
        update: 0,
        ack: watch::channel(Some(Arc::clone(&selected))).0,
    };
    let budget = Duration::from_secs(1);
    let (publish, desired) = watch::channel(None);
    drop(publish);
    let result = pump.one_connection(desired, &socket, budget).await;
    assert_eq!(result.unwrap_err().kind(), ErrorKind::BrokenPipe);
    assert!(pump.ack.borrow().is_none());

    pump.ack.send_replace(Some(Arc::clone(&selected)));
    let (_publish, desired) = watch::channel(Some(selected));
    let result = pump.one_connection(desired, &socket, budget).await;
    assert!(matches!(
        result.unwrap_err().kind(),
        ErrorKind::NotFound | ErrorKind::PermissionDenied
    ));
    assert!(pump.ack.borrow().is_none());
    assert_eq!(pump.update, 0);
    assert!(!missing.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn managed_commit_republishes_only_the_exact_pinned_voice() {
    use crate::media::{tests::Scratch, voice_identity::voice_key};
    use rptadv_peer_support::working_files::{
        WorkingFiles,
        transaction::{VOICE_DIRECTORY, VOICE_MODEL, new_identity},
    };

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for changed_sibling in [false, true] {
        let root = Scratch::private();
        let store = WorkingFiles::provision(&root.0, new_identity().unwrap()).unwrap();
        let lease = store.provisioning_writer_lease().unwrap();
        let guard = store.try_edit().unwrap();
        let id = new_identity().unwrap();
        let directory = root.0.join(VOICE_DIRECTORY).join(id.to_string());
        let selector = directory.join(VOICE_MODEL);
        guard
            .create_voice(lease, id, b"voice", br#"{"audio":{"sample_rate":16000}}"#)
            .unwrap();
        assert!(guard.append_voice(lease, id, 0, 6, b"abcdef").unwrap());
        let draft = guard.open_voice_draft(lease, id, 6).unwrap();
        let prepared = prepare(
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
            ],
        );
        let mut host = crate::host::tests::prewarm_station(prepared);
        let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
        let owners: Vec<_> = host
            .runtime
            .confirm_station_replacements_with_media(&configuration)
            .unwrap()
            .cloned()
            .collect();
        let [owner] = owners.as_slice() else {
            panic!("one confirmed port");
        };
        let selected = ConfirmedSet::capture(owners.iter(), Arc::clone(&configuration)).unwrap();
        let before = selected.bindings().unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].fingerprint, voice_key(&selector));
        let publisher = host.media.speech_selection.clone();
        publisher.publish(Some(Arc::clone(&selected)));
        publisher.acknowledge_for_test(Some(selected));
        let (_, old_model, old_permit) = publisher.client().offer(owner, &selector).unwrap();

        let promotions = publisher.promotions();
        let mut promotion = promotions.prepare(&selector, &draft);
        promotion.withdraw();
        assert!(!old_permit.current());
        guard.commit_voice(lease, draft).unwrap();
        if changed_sibling {
            // The committed pair is valid, but its formerly confirmed runtime
            // dependency changed while the selection was withdrawn.
            std::fs::write(directory.join("tokens.txt"), b"changed").unwrap();
        }
        promotion.finish(Ok(()));
        let current = publisher.selected_for_test().unwrap();
        publisher.acknowledge_for_test(Some(Arc::clone(&current)));
        let offer = publisher.client().offer(owner, &selector);
        if changed_sibling {
            assert!(
                offer.is_none(),
                "a stale fingerprint must not revive the voice"
            );
            assert!(current.bindings().unwrap().is_empty());
        } else {
            let (_, model, permit) = offer.expect("the pinned commit must restore the voice");
            assert_ne!(model, old_model);
            assert!(permit.current());
            let bindings = current.bindings().unwrap();
            assert_eq!(bindings[0].fingerprint, voice_key(&selector));
            assert_eq!(bindings[0].model, model);
        }
        assert!(host.fixture_stop(20));
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires separate installed paired-systemd speech companion fixture"]
fn installed_control_discards_retired_and_superseded_selections() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(installed_control_discards_retired_and_superseded_selections_async());
}

#[cfg(target_os = "linux")]
async fn installed_control_discards_retired_and_superseded_selections_async() {
    let profile = prepare(
        &[(LOCAL, "1000", json!({}))],
        &[(
            LOCAL,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    let mut host = crate::host::tests::prewarm_station(profile);
    let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
    let owners: Vec<_> = host
        .runtime
        .confirm_station_replacements_with_media(&configuration)
        .unwrap()
        .cloned()
        .collect();
    assert_eq!(owners.len(), 1);
    let retired = ConfirmedSet::capture(owners.iter(), configuration.clone()).unwrap();
    assert!(host.fixture_stop(20));
    assert!(!retired.still_selected());
    let mut pump = ControlPump {
        binding: Arc::default(),
        cache: None,
        update: 0,
        ack: watch::channel(None).0,
    };
    let budget = Duration::from_secs(3);
    let (publish, desired) = watch::channel(Some(retired));
    drop(publish);
    let result = pump
        .one_connection(desired, Path::new(ENDPOINT), budget)
        .await;
    assert_eq!(result.unwrap_err().kind(), ErrorKind::BrokenPipe);
    assert_eq!(pump.update, 0);
    assert!(pump.ack.borrow().is_none());

    // Capture the first snapshot before its connection negotiation yields.
    // A newer confirmation must displace it before any snapshot is sent.
    let first = ConfirmedSet::capture(std::iter::empty(), configuration.clone()).unwrap();
    let second = ConfirmedSet::capture(std::iter::empty(), configuration).unwrap();
    let (publish, desired) = watch::channel(Some(first));
    let mut confirmed = pump.ack.subscribe();
    let connection = async {
        let mut future = std::pin::pin!(pump.one_connection(desired, Path::new(ENDPOINT), budget));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(future.as_mut().poll(&mut cx).is_pending());
        publish.send_replace(Some(second.clone()));
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(future, async {
                loop {
                    if confirmed
                        .borrow()
                        .as_ref()
                        .is_some_and(|seen| Arc::ptr_eq(seen, &second))
                    {
                        break;
                    }
                    confirmed.changed().await.unwrap();
                }
                publish.send_replace(None);
            })
            .0
        })
        .await
        .expect("real companion did not acknowledge the latest selection");
        assert_eq!(result.unwrap_err().kind(), ErrorKind::BrokenPipe);
    };
    connection.await;
    assert_eq!(pump.update, 1, "superseded selection must not be sent");
    assert!(pump.ack.borrow().is_none());
}

thread_local! {
    static AFTER_BINDING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static AFTER_ACK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

// Test-only scheduling points; the real control snapshot and receipt still
// cross the authenticated installed service boundary.
pub(super) fn after_binding() {
    AFTER_BINDING.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
}
pub(super) fn after_ack() {
    AFTER_ACK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires separate installed paired-systemd speech companion fixture"]
fn installed_control_suppresses_selection_retired_during_binding_or_ack() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(installed_control_suppresses_selection_retired_during_binding_or_ack_async());
}

#[cfg(target_os = "linux")]
async fn installed_control_suppresses_selection_retired_during_binding_or_ack_async() {
    let budget = Duration::from_secs(3);
    let mut pump = ControlPump {
        binding: Arc::default(),
        cache: None,
        update: 0,
        ack: watch::channel(None).0,
    };
    for after_receipt in [false, true] {
        let profile = prepare(
            &[(LOCAL, "1000", json!({}))],
            &[(
                LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            )],
        );
        let mut host = crate::host::tests::prewarm_station(profile);
        let configuration = Arc::clone(host.runtime.modular_configuration().unwrap());
        let owners: Vec<_> = host
            .runtime
            .confirm_station_replacements_with_media(&configuration)
            .unwrap()
            .cloned()
            .collect();
        let set = ConfirmedSet::capture(owners.iter(), configuration).unwrap();
        let retired = set.clone();
        let did_retire = std::rc::Rc::new(std::cell::Cell::new(false));
        let observed = did_retire.clone();
        let hook = move || {
            assert!(host.fixture_stop(20));
            assert!(!retired.still_selected());
            observed.set(true);
        };
        if after_receipt {
            AFTER_ACK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        } else {
            AFTER_BINDING.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        }
        let (publish, desired) = watch::channel(Some(set));
        drop(publish);
        let result = pump
            .one_connection(desired, Path::new(ENDPOINT), budget)
            .await;
        assert_eq!(result.unwrap_err().kind(), ErrorKind::BrokenPipe);
        assert!(did_retire.get());
        assert_eq!(pump.update, u64::from(after_receipt));
        assert!(pump.ack.borrow().is_none());
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires separate installed paired-systemd speech companion fixture"]
async fn installed_control_never_acknowledges_a_snapshot_superseded_during_receipt() {
    let configuration = Arc::clone(prepare(&[], &[]).runtime());
    let old = ConfirmedSet::capture(std::iter::empty(), configuration.clone()).unwrap();
    let next = ConfirmedSet::capture(std::iter::empty(), configuration).unwrap();
    let (publish, desired) = watch::channel(Some(old));
    let mut pump = ControlPump {
        binding: Arc::default(),
        cache: None,
        update: 0,
        ack: watch::channel(None).0,
    };
    let mut acknowledged = pump.ack.subscribe();
    let latest = next.clone();
    let change = publish.clone();
    AFTER_ACK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            change.send_replace(Some(latest));
        }))
    });
    let timeout = Duration::from_secs(5);
    let result = tokio::time::timeout(timeout, async {
        tokio::join!(
            pump.one_connection(desired, Path::new(ENDPOINT), timeout),
            async {
                loop {
                    if let Some(seen) = acknowledged.borrow().as_ref() {
                        assert!(Arc::ptr_eq(seen, &next));
                        break;
                    }
                    acknowledged.changed().await.unwrap();
                }
                publish.send_replace(None);
            }
        )
        .0
    })
    .await
    .expect("latest real speech receipt was not acknowledged");
    assert_eq!(result.unwrap_err().kind(), ErrorKind::BrokenPipe);
    assert_eq!(pump.update, 2);
    assert!(pump.ack.borrow().is_none());
}

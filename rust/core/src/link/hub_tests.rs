use super::*;

#[test]
fn peer_identity_keeps_operator_aliases_separate_from_private_addresses() {
    use crate::link::{IdentityError, PeerIdentity, ProtocolId};

    assert!(PeerIdentity::matches_protocol(
        "506315",
        Some(ProtocolId::AllStarLink)
    ));
    assert!(PeerIdentity::matches_protocol(
        "3009999",
        Some(ProtocolId::EchoLink)
    ));
    for protocol in [ProtocolId::Phone, ProtocolId::WebRtc] {
        assert!(!PeerIdentity::matches_protocol("506315", Some(protocol)));
    }

    let address = "abcdef12-3456-7890-abcd-ef1234567890";
    let binding = uuid::Uuid::parse_str(address).unwrap();
    let peer = PeerIdentity::mute_target(&format!("webrtc:{address}")).unwrap();
    assert_eq!(peer.webrtc_binding(), Some(binding));
    assert_eq!(peer.wire_identity(), address);
    assert_eq!(peer.operator_alias(), None);
    for invalid in [
        "webrtc:invalid".into(),
        format!("webrtc:{}", address.to_uppercase()),
    ] {
        assert_eq!(PeerIdentity::mute_target(&invalid), Err(IdentityError));
    }
}

#[test]
fn egress_wire_topology_is_bounded_without_truncating_local_status() {
    let mut hub = LinkManager::new("1000").unwrap();
    for node in 2000..3000 {
        hub.attach(&node.to_string(), Mode::TRANSCEIVE, false)
            .unwrap();
    }
    assert_eq!(hub.full_topology().split(',').count(), 1000);
    let messages = crate::link::TopologyManager::default().publish(&hub, 0);
    assert_eq!(messages.len(), 1000);
    for (_, message) in messages {
        assert!(
            message.len() <= 1488,
            "{} bytes exceed IAX text payload",
            message.len()
        );
        assert!(message.ends_with("R000000"));
    }
}

#[test]
fn incoming_priority_member_uses_the_current_access_policy() {
    let mut hub = LinkManager::new("1000").unwrap();
    let denied = AccessPolicy::new("", "2000").unwrap();
    assert_eq!(
        hub.admit_incoming_member("2000", true, &denied, None),
        Err(AdmissionError::Denied)
    );

    let allowed = AccessPolicy::new("2000", "").unwrap();
    assert_eq!(
        hub.admit_incoming_member("2000", true, &allowed, None),
        Ok(())
    );
}

#[test]
fn grouped_topology_evidence_tracks_only_the_direct_group_member() {
    let mut hub = LinkManager::new("1000").unwrap();
    hub.attach_group("2000", Mode::TRANSCEIVE, true, Some("north"))
        .unwrap();
    hub.attach("3000", Mode::TRANSCEIVE, true).unwrap();

    assert_eq!(
        hub.topology_evidence("2000", Some("north")),
        TopologyEvidence(vec![("2000".into(), 'D')])
    );
}

#[test]
fn topology_marks_fallback_standby_local_only_without_changing_its_runtime_mode() {
    let mut hub = LinkManager::new("1000").unwrap();
    let selection = crate::link::GroupSelection::new();
    let member = |slot| {
        GroupMemberSelection::new(
            "network",
            std::num::NonZeroUsize::new(slot).unwrap(),
            selection.clone(),
        )
    };
    hub.attach_member("2000", Mode::TRANSCEIVE, true, Some(member(1)))
        .unwrap();
    hub.attach_member("3000", Mode::TRANSCEIVE, true, Some(member(2)))
        .unwrap();
    hub.attach("4000", Mode::MONITOR, true).unwrap();
    selection.callback_slot(true);

    assert_eq!(hub.full_topology(), "T2000,L3000,R4000");
    let status = hub.snapshot();
    assert!(
        status
            .iter()
            .any(|link| link.name == "3000" && link.mode == Mode::MONITOR && link.local_only)
    );
}

#[test]
fn disconnect_permanent_all_pauses_and_invalidates_inflight_retries() {
    let mut hub = LinkManager::new("1000").unwrap();
    hub.retain_retry("2000", Mode::TRANSCEIVE, 0).unwrap();
    let attempt = hub.take_retry(0).unwrap();

    assert!(hub.disconnect_permanent_all().is_empty());
    assert_eq!(hub.publish_retry(&attempt), Err(AdmissionError::Stale));
    assert!(
        hub.snapshot()
            .iter()
            .any(|peer| peer.name == "2000" && peer.paused)
    );
}

#[test]
fn only_unexpected_outages_retry_automatically() {
    for permanent in [false, true] {
        let mut hub = LinkManager::new("1000").unwrap();
        hub.attach_outgoing_member("2000", Mode::TRANSCEIVE, permanent, None)
            .unwrap();
        hub.end("2000");
        hub.reclaim("2000", 10);
        assert_eq!(hub.take_retry(10).unwrap().name(), "2000");

        let mut hub = LinkManager::new("1000").unwrap();
        hub.attach_outgoing_member("2000", Mode::TRANSCEIVE, permanent, None)
            .unwrap();
        hub.remote_hangup("2000");
        hub.end("2000");
        hub.reclaim("2000", 10);
        assert!(hub.take_retry(u64::MAX).is_none());
        assert!(!hub.member_unavailable("2000"));
        let status = hub.snapshot();
        assert_eq!(status.len(), usize::from(permanent));
        if permanent {
            assert!(status[0].paused);
            assert!(hub.owns_permanent("2000"));
        }
        assert_eq!(
            hub.resume_permanent_retry("2000", Mode::TRANSCEIVE, 20),
            permanent,
        );
        assert_eq!(hub.take_retry(20).is_some(), permanent);
    }
}

#[test]
fn explicit_reconnect_resumes_only_a_matching_paused_permanent_retry() {
    let mut hub = LinkManager::new("1000").unwrap();
    hub.attach("2000", Mode::MONITOR, false).unwrap();
    hub.disconnect_all();

    assert!(!hub.resume_permanent_retry("3000", Mode::TRANSCEIVE, 10));
    assert!(!hub.resume_permanent_retry("2000", Mode::TRANSCEIVE, 10));
    assert!(hub.snapshot().iter().any(|peer| peer.name == "2000"));
    assert!(!hub.active_permanent("2000", Mode::MONITOR));

    hub.retain_retry("4000", Mode::TRANSCEIVE, 0).unwrap();
    assert!(!hub.resume_permanent_retry("4000", Mode::TRANSCEIVE, 10));
    hub.disconnect_permanent_all();
    assert!(hub.resume_permanent_retry("4000", Mode::MONITOR, 20));
    let attempt = hub.take_retry(20).unwrap();
    assert_eq!(
        (attempt.name.as_str(), attempt.mode),
        ("4000", Mode::MONITOR)
    );
}

#[test]
fn permanent_recovery_uses_group_ownership_when_another_peer_advertises_the_target() {
    for grouped in [false, true] {
        let mut hub = LinkManager::new("1000").unwrap();
        let member = grouped.then(|| {
            GroupMemberSelection::new(
                "north",
                std::num::NonZeroUsize::MIN,
                crate::link::GroupSelection::new(),
            )
        });
        hub.attach_member("2000", Mode::MONITOR, true, member)
            .unwrap();
        hub.attach("3000", Mode::TRANSCEIVE, false).unwrap();
        let manual = if grouped {
            &[][..]
        } else {
            &[("2000", Mode::MONITOR)][..]
        };
        assert_eq!(hub.manual_permanent_links().collect::<Vec<_>>(), manual);
        assert_eq!(hub.active_permanent("2000", Mode::MONITOR), !grouped);

        hub.end("2000");
        assert!(!hub.active_permanent("2000", Mode::MONITOR));
        hub.reclaim("2000", 10);
        assert_eq!(hub.manual_permanent_links().collect::<Vec<_>>(), manual);
        assert_eq!(hub.active_permanent("2000", Mode::MONITOR), !grouped);
        let mut attempt = hub.take_retry(10).unwrap();
        hub.update_topology("3000", b"L T2000").unwrap();
        assert!(!hub.active_permanent("2000", Mode::MONITOR));
        if !grouped {
            assert_eq!(hub.publish_retry(&attempt), Err(AdmissionError::Loop));
            hub.finish_retry(attempt, false, 10);
            assert!(!hub.active_permanent("2000", Mode::MONITOR));
            assert!(hub.take_retry(10_000).is_none());
            hub.update_topology("3000", b"L T4000").unwrap();
            assert!(hub.active_permanent("2000", Mode::MONITOR));
            attempt = hub.take_retry(10_000).unwrap();
        }
        hub.publish_retry(&attempt).unwrap();
        hub.finish_retry(attempt, true, 10_000);
        assert_eq!(hub.attached_group_member("2000", "north"), grouped);
        assert_eq!(hub.active_permanent("2000", Mode::MONITOR), !grouped);
        assert_eq!(hub.manual_permanent_links().collect::<Vec<_>>(), manual);
    }
}

#[test]
fn scoped_disconnect_cancels_temporary_recovery_and_preserves_permanent_intent() {
    let mut hub = LinkManager::new("1000").unwrap();
    let asl = Some(ProtocolId::AllStarLink);
    hub.attach("2000", Mode::MONITOR, true).unwrap();
    hub.attach("3000", Mode::TRANSCEIVE, false).unwrap();
    assert_eq!(hub.disconnect_all(), ["2000", "3000"]);

    hub.resume_permanent_filtered(10, asl);
    let pending = hub.take_retry(10).unwrap();
    assert_eq!(pending.name(), "2000");
    assert!(hub.take_retry(10).is_none());

    assert!(hub.disconnect_filtered(false, asl).is_empty());
    assert_eq!(hub.publish_retry(&pending), Err(AdmissionError::Stale));
    let status = hub.snapshot();
    let [remaining] = status.as_slice() else {
        panic!("only the permanent retry should remain");
    };
    assert_eq!(remaining.name, "2000");
    assert!(remaining.permanent && remaining.retrying && remaining.paused);

    hub.resume_permanent_filtered(20, asl);
    let retry = hub.take_retry(20).unwrap();
    assert_eq!((retry.name(), retry.mode()), ("2000", Mode::MONITOR));
    hub.publish_retry(&retry).unwrap();
    hub.finish_retry(retry, true, 20);
    assert!(hub.active_permanent("2000", Mode::MONITOR));
    assert!(hub.take_retry(20).is_none());
}

#[test]
fn ungrouped_permanent_recovery_only_satisfies_an_active_matching_link() {
    let mut hub = LinkManager::new("1000").unwrap();
    hub.retain_retry("2000", Mode::MONITOR, 1).unwrap();
    assert!(hub.active_permanent("2000", Mode::MONITOR));
    assert!(!hub.active_permanent("2000", Mode::TRANSCEIVE));
    assert!(!hub.active_permanent("3000", Mode::MONITOR));

    hub.attach("5000", Mode::TRANSCEIVE, false).unwrap();
    hub.update_topology("5000", b"L T2000").unwrap();
    assert!(!hub.active_permanent("5000", Mode::TRANSCEIVE));
    assert!(!hub.active_permanent("2000", Mode::MONITOR));
    hub.end("5000");
    assert!(hub.active_permanent("2000", Mode::MONITOR));
    hub.reclaim("5000", 2);

    hub.disconnect_permanent_all();
    assert!(!hub.active_permanent("2000", Mode::MONITOR));
    hub.resume_permanent_retries(10);
    assert!(hub.active_permanent("2000", Mode::MONITOR));

    let answered = hub.take_retry(10).unwrap();
    hub.publish_retry(&answered).unwrap();
    assert!(hub.active_permanent("2000", Mode::MONITOR));
    hub.end("2000");
    // The ended direct transport still reserves this name while being reclaimed.
    assert!(!hub.active_permanent("2000", Mode::MONITOR));
    hub.finish_retry(answered, true, 11);
    hub.reclaim("2000", 12);
    assert!(hub.active_permanent("2000", Mode::MONITOR));

    hub.retain_retry_group("3000", Mode::MONITOR, 10, Some("north"))
        .unwrap();
    assert!(!hub.active_permanent("3000", Mode::MONITOR));
}

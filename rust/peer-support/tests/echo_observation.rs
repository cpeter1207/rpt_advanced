//! Metadata presentation is shared by both non-audio host adapters.
use rptadv_peer_support::echolink::{abi, host};

#[test]
fn account_status_without_peers_preserves_identity_failure_and_proxy_provenance() {
    let mut record = abi::AccountObservation {
        state: 3,
        transport: 1,
        node_number: 1234567,
        generation: 9,
        directory_failures: 4,
        retry_in_ms: 30000,
        snapshot_age_ms: u64::MAX,
        ..Default::default()
    };
    record.callsign[..8].copy_from_slice(b"KG0BP-R\n");
    record.proxy.admitted = 12;
    record.proxy.sent = 10;
    record.proxy.queued_bytes = 84;
    let text = host::describe_account("524950", &record);
    for expected in [
        "local=524950",
        "callsign=\"KG0BP-R\\n\"",
        "node=1234567",
        "state=retrying",
        "generation=9",
        "directory-failures=4",
        "retry-in=30000ms",
        "snapshot-age=unknown",
        "proxy-admitted=12",
        "proxy-sent=10",
        "proxy-queued-bytes=84",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    assert!(
        !text.contains('\n'),
        "foreign bytes cannot inject log lines"
    );
}

#[cfg(all(feature = "echo-snapshots", target_os = "linux"))]
#[test]
fn snapshots_round_trip_full_width_counters_and_refuse_unknown_fields() {
    let mut account = abi::AccountObservation {
        generation: u64::MAX,
        ..Default::default()
    };
    account.callsign[..6].copy_from_slice(b"N0CALL");
    account.proxy.sent = u64::MAX;
    let mut record = serde_json::to_value(account).unwrap();
    let observed: abi::AccountObservation = serde_json::from_value(record.clone()).unwrap();
    assert_eq!(observed.generation, account.generation);
    assert_eq!(observed.callsign, account.callsign);
    assert_eq!(observed.proxy.sent, account.proxy.sent);
    record["proxy"]["unknown"] = true.into();
    assert!(serde_json::from_value::<abi::AccountObservation>(record).is_err());

    let mut peer = abi::PeerObservation {
        text_admitted: 3,
        ..Default::default()
    };
    peer.jitter.late_drops = u64::MAX;
    let mut record = serde_json::to_value(peer).unwrap();
    let observed: abi::PeerObservation = serde_json::from_value(record.clone()).unwrap();
    assert_eq!(observed.text_admitted, peer.text_admitted);
    assert_eq!(observed.jitter.late_drops, peer.jitter.late_drops);
    record["unknown"] = true.into();
    assert!(serde_json::from_value::<abi::PeerObservation>(record).is_err());
}

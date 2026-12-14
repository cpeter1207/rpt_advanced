//! Exercise live peer media on a hub using the normal station lifecycle.

use super::*;
use std::sync::atomic::Ordering;

fn port(audio: Value) -> PreparedConfiguration {
    station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[
            (LOCAL, Kind::Interface, "", json!({"audio":audio})),
            (
                LOCAL,
                Kind::Allstarlink,
                "",
                json!({"enabled":true,"node_number":1000,"iax":{"registration_url":""}}),
            ),
        ],
    )
}

/// A hub must start even if the host cannot open a physical radio.
unsafe extern "C" fn refuse_radio(
    _: *mut c_void,
    _: *const c_void,
    _: usize,
    _: *mut *mut c_void,
) -> i32 {
    -1
}

#[test]
fn network_hub_forwards_peer_audio_to_other_members_without_echo() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let configuration = port(json!({"backend":"network_hub"}));
    let mut binding = station::BINDING.0;
    binding.open_prepared = Some(refuse_radio);
    let mut table = service_table();
    table.station_binding = &binding;
    // SAFETY: the table's borrowed station binding remains live until the host drops.
    let services = unsafe { HostServices::open(&table) }.unwrap();
    let epoch = Instant::now();
    let time = || RuntimeClock {
        now_ms: epoch.elapsed().as_millis() as u64 + 10,
        ..clock()
    };
    let mut host = Host::fixture_start(configuration, media(), services, epoch, time()).unwrap();

    let mut connect = |remote| {
        let (io, state) = peer(48_000);
        host.accept_verified_peer(LOCAL, remote, io, time())
            .unwrap();
        pump_until(&mut host, |host| {
            named_peer_ready(host, remote)
                && host.runtime.status(time().now_ms)[0].1.retiring.is_none()
        });
        state
    };
    let talker = connect("2000");
    let listeners = [connect("3000"), connect("4000")];
    {
        let mut talker = talker.lock().unwrap();
        talker.input.push_back(Input::Text(b"!NEWKEY1!"));
        // Prime the ordinary 260 ms peer receive buffer without overflowing it.
        talker
            .input
            .extend((0..16).map(|_| Input::Audio(vec![0.25; 960])));
    }

    let test_audio = |sample: &f32| (0.23..=0.27).contains(sample);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !listeners.iter().all(|listener| {
        listener
            .lock()
            .unwrap()
            .audio
            .iter()
            .filter(|sample| test_audio(sample))
            .count()
            >= 480
    }) {
        if Instant::now() >= deadline {
            let media: Vec<_> = std::iter::once(&talker)
                .chain(&listeners)
                .map(|state| {
                    let state = state.lock().unwrap();
                    let maximum = state.audio.iter().copied().fold(0.0, f32::max);
                    (state.input.len(), state.audio.len(), maximum)
                })
                .collect();
            panic!(
                "both listeners must receive the talker; (pending, frames, peak)={media:?}; {}",
                host.status_text(LOCAL).unwrap()
            );
        }
        host.pump(time()).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }

    assert!(
        !host
            .runtime
            .node(LOCAL)
            .unwrap()
            .radio_receive_status()
            .active
    );
    assert!(host.fixture_stop(time().now_ms));
    assert!(
        !talker.lock().unwrap().audio.iter().any(test_audio),
        "a hub must not send a peer's own audio back to it"
    );
}

#[test]
fn network_hub_handoff_restores_the_clock_after_a_failed_physical_open() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let hub = || port(json!({"backend":"network_hub"}));
    let physical = || configuration("usb", &[]);
    let mut host =
        Host::fixture_start(hub(), media(), services(), Instant::now(), clock()).unwrap();
    let reload = |host: &mut Host, configuration: fn() -> PreparedConfiguration| {
        let mut completed = None;
        pump_until(host, |host| {
            match host.fixture_reload(configuration(), clock()) {
                Err(RuntimeError::Busy) => false,
                outcome => {
                    completed = Some(outcome);
                    true
                }
            }
        });
        completed.expect("reload must reach the device handoff")
    };
    let active_stream = |host: &mut Host, previous, expect_hub| {
        let status = host.leases[0].1.lock().unwrap().status.clone();
        pump_until(host, |host| {
            status.source_clock.stream() > previous
                && status.receive_sample_time().is_some()
                && status.recent_transmit_request(clock().now_ms).is_some()
                && host.runtime.status(clock().now_ms)[0].1.retiring.is_none()
        });
        assert_eq!(
            host.radio_preparation
                .active_plan(LOCAL)
                .unwrap()
                .station
                .is_network_hub(),
            expect_hub
        );
        status.source_clock.stream()
    };
    let stream = active_stream(&mut host, 0, true);
    let revision = host.runtime.revision();
    let port_id = LOCAL.parse().unwrap();
    let preview_revision = host.radio_preparation.revision.clone().unwrap();
    let owner = host.handoff_owner(LOCAL).unwrap();
    assert!(matches!(
        host.radio_preparation
            .active_plan(LOCAL)
            .unwrap()
            .station
            .inspect(),
        Err(crate::configuration_radio::PreparationError::Unsupported(
            "network_hub"
        ))
    ));
    assert!(matches!(
        host.begin_radio_preview(
            port_id,
            preview_revision.clone(),
            owner,
            Some(hub().runtime())
        ),
        Ok(None)
    ));
    assert!(matches!(
        host.begin_radio_preview(port_id, preview_revision, owner, Some(physical().runtime())),
        Err(RuntimeError::Rejected)
    ));

    crate::fixture::RADIO_OPEN_RESULT.store(1, Ordering::Release);
    let failed_reload = reload(&mut host, physical);
    let pending_failure = crate::fixture::RADIO_OPEN_RESULT.swap(0, Ordering::AcqRel);
    assert_eq!(failed_reload, Err(RuntimeError::Device));
    assert_eq!(
        pending_failure, 0,
        "the physical open fault must be consumed"
    );
    assert_eq!(host.runtime.revision(), revision);
    let restored = active_stream(&mut host, stream, true);

    reload(&mut host, physical).unwrap();
    let physical_stream = active_stream(&mut host, restored, false);
    reload(&mut host, hub).unwrap();
    let latest_hub_stream = active_stream(&mut host, physical_stream, true);

    let edit = || {
        configuration(
            "usb",
            &[
                (
                    Kind::Interface,
                    "",
                    json!({"audio":{"backend":"network_hub"}}),
                ),
                (
                    Kind::TxSignaling,
                    "",
                    json!({"ptt":{"timing":{"hang_ms":500}}}),
                ),
            ],
        )
    };
    let preview_revision = host.radio_preparation.revision.clone().unwrap();
    let owner = host.handoff_owner(LOCAL).unwrap();
    assert!(matches!(
        host.begin_radio_preview(port_id, preview_revision, owner, Some(edit().runtime())),
        Err(RuntimeError::Rejected)
    ));
    reload(&mut host, edit).unwrap();
    assert_eq!(
        host.leases[0]
            .1
            .lock()
            .unwrap()
            .status
            .source_clock
            .stream(),
        latest_hub_stream,
        "changing controller timing on the hub should keep its clock"
    );
    assert!(host.fixture_stop(clock().now_ms));
}

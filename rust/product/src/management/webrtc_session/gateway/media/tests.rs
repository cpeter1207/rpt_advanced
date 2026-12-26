use super::super::sdk;
use super::{Grant, OwnedSpan, Path, Pump, Worker, now_ns, run_pcm};
use crate::{
    host::webrtc::Endpoint,
    link::{
        ring::{InboundConsumer, InboundPolicy, InboundRing},
        session::status::ReceiveStatus,
        source_clock::SourceClock,
    },
};
use rpt_advanced_core::{
    audio::{AudioSpan, LinkAudioProducer, LinkAudioQueue},
    link::PeerSignals,
};
use rptadv_gateway_media_sdk::{Audio, Event, EventKind, Events, HardRelease, ScheduledReceive};
use std::{
    os::{fd::AsFd, unix::net::UnixStream},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

struct Fixture {
    endpoint: Endpoint,
    outbound: LinkAudioProducer,
    inbound: InboundConsumer,
    station: (Worker, Audio),
    remote: Worker,
    microphone: Audio,
    events: Events,
    grant: Grant,
}

fn fixture() -> Fixture {
    let clock = Arc::new(SourceClock::new(Instant::now() - Duration::from_secs(1)));
    clock.restart();
    let (outbound, egress) = LinkAudioQueue::new(48_000, 32).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock, egress);
    let reply =
        PeerSignals::for_revocable_webrtc(Uuid::from_u128(4), Arc::new(AtomicBool::new(false)))
            .reply_target();
    reply.bind_media_isolation(endpoint.isolation.clone());
    let (ingress, inbound) = InboundRing::redirected(48_000, InboundPolicy::Peer, &reply).unwrap();
    endpoint.ingress = ingress;
    let grant = Grant {
        station: Uuid::from_u128(1),
        worker: Uuid::from_u128(2),
        endpoint: Uuid::from_u128(3),
        generation: 4,
        downlink: 0,
        uplink: 0,
        rate: 48_000,
        expires: now_ns() + 3_000_000_000,
    };
    let (a, b) = UnixStream::pair().unwrap();
    let offer = sdk().unwrap().offer(a.as_fd(), &grant.pcm()).unwrap();
    let (mut remote, microphone) = sdk()
        .unwrap()
        .accept_offer(b.as_fd(), &grant.pcm())
        .unwrap();
    let events = remote.open_events().unwrap();
    Fixture {
        endpoint,
        outbound,
        inbound,
        station: offer.confirm().unwrap(),
        remote,
        microphone,
        events,
        grant,
    }
}

async fn until(mut ready: impl FnMut() -> bool) {
    timeout(Duration::from_secs(1), async {
        while !ready() {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn downlink_preserves_source_age_and_resets_and_never_grants_a_listener_input() {
    let mut f = fixture();
    let mut received = f.remote.open_scheduled_receive().unwrap();
    let clock = f.endpoint.clock.clone();
    let observer = f.endpoint.ingress.observer();
    let pump = Pump::start(f.endpoint, f.station, &f.grant, None).unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    let old = clock.now_ns() - 250_000_000;
    let span = |position, birth| AudioSpan {
        source_start: position,
        generation: 3,
        stream: clock.stream(),
        burst: 5,
        born_ns: birth,
    };
    let birth = clock.now_ns() - 30_000_000;
    assert_eq!(f.outbound.write(span(0, None), &[0.5; 480]), 0);
    assert_eq!(f.outbound.write(span(480, Some(old)), &[0.5; 480]), 0);
    assert_eq!(f.outbound.write(span(960, Some(birth)), &[0.25; 480]), 0);
    assert_eq!(
        f.outbound
            .write(span(1440, Some(birth + 10_000_000)), &[0.1; 480]),
        0
    );
    let mut blocks = Vec::new();
    until(|| {
        blocks.extend(read_scheduled(&mut received));
        blocks.len() == 2
    })
    .await;
    assert_eq!(blocks[0].position, 960);
    assert_eq!(blocks[0].samples(), &[0.25; 480]);
    assert!(blocks[0].reset && !blocks[1].reset);
    assert!(blocks[0].expires <= now_ns() + 170_000_000);
    assert_eq!(blocks[1].position, 1440);
    clock.restart();
    assert_eq!(
        f.outbound
            .write(span(1920, Some(clock.now_ns())), &[0.25; 480]),
        0
    );
    until(|| {
        blocks.extend(read_scheduled(&mut received));
        blocks.len() == 3
    })
    .await;
    assert!(blocks[2].reset);
    let now = now_ns();
    let expires = now + 80_000_000;
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 1,
                    expires
                }
            )
            .unwrap()
    );
    assert!(
        f.microphone
            .publish_received(now, 0, expires, now, &[0.5; 480])
            .unwrap()
    );
    sleep(Duration::from_millis(15)).await;
    assert!(pump.active() && pump.muted());
    assert_eq!(observer.signals().pcm_epoch(), 0);
    assert!(!observer.signals().radio_keyed());
    assert!(pump.renew(&f.grant).is_err());
    let extension = Grant {
        expires: f.grant.expires + 100_000_000,
        ..f.grant
    };
    pump.renew(&extension).unwrap();
    drop(pump);
    assert!(observer.signals().ended());
    peer.abort();
}

#[tokio::test]
async fn a_station_lease_needs_key_and_original_pcm_and_does_not_survive_worker_loss() {
    let mut f = fixture();
    let isolation = f.endpoint.isolation.clone();
    let observer = f.endpoint.ingress.observer();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let pump = Pump::start(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    let now = now_ns();
    assert!(
        f.microphone
            .publish_received(now, 0, now + 50_000_000, now, &[0.5; 480])
            .unwrap()
    );
    sleep(Duration::from_millis(10)).await;
    assert_eq!(observer.signals().pcm_epoch(), 0);
    assert!(!pump.muted());
    let now = now_ns();
    let expires = now + 80_000_000;
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 1,
                    expires
                }
            )
            .unwrap()
    );
    assert!(
        f.microphone
            .publish_received(now, 480, expires, now, &[0.3; 480])
            .unwrap()
    );
    until(|| observer.signals().radio_keyed()).await;
    assert_eq!(keys.key(), Some(true));
    assert_eq!(f.inbound.observe().unwrap().available_samples, 480);
    let key_epoch = observer.signals().receive_epoch();
    let pcm_epoch = observer.signals().pcm_receive_epoch();
    until(|| now_ns() >= expires).await;
    assert_eq!(observer.signals().pcm_receive_epoch(), pcm_epoch);
    assert_eq!(observer.signals().receive_epoch(), key_epoch);
    assert!(
        observer.signals().radio_keyed(),
        "sample lapse keeps the watchdog key"
    );
    let now = now_ns();
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(false),
                    token: 2,
                    expires: now + 50_000_000,
                }
            )
            .unwrap()
    );
    until(|| !observer.signals().radio_keyed()).await;
    assert_eq!(keys.key(), Some(false));
    let guard = isolation.hold().unwrap();
    assert!(pump.muted());
    let now = now_ns();
    let expires = now + 80_000_000;
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 3,
                    expires
                }
            )
            .unwrap()
    );
    assert!(
        f.microphone
            .publish_received(now, 960, expires, now, &[0.25; 480])
            .unwrap()
    );
    sleep(Duration::from_millis(12)).await;
    drop(guard);
    assert_eq!(observer.signals().pcm_epoch(), 1);
    peer.abort();
    until(|| !pump.active()).await;
    assert!(observer.signals().ended());
    assert!(pump.renew(&f.grant).is_err());
}

#[test]
fn operator_mute_and_unmute_between_polls_revoke_prior_audio_even_at_the_same_level() {
    use crate::{
        fixture::station::LOCAL,
        host::tests::commands::{at, command_host},
    };
    use rpt_advanced_core::{command_language::prepare_runtime_action, link::PeerIdentity};
    use serde_json::json;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut host = command_host(json!({}));
    let mut f = fixture();
    let observer = f.endpoint.ingress.observer();
    let reply = observer.signals().reply_target();
    host.runtime
        .node(LOCAL)
        .unwrap()
        .links()
        .attach_ingress(PeerIdentity::webrtc(reply.webrtc_binding().unwrap()), reply)
        .unwrap();
    let action = prepare_runtime_action(
        &json!({"action":"rx_mute_toggle","target":"peers","link_type":"webrtc"}),
    )
    .unwrap();
    let mut toggle = || {
        host.runtime
            .management_action(LOCAL.parse().unwrap(), "operator", &action, at(10))
            .unwrap();
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let keys = Arc::new(ReceiveStatus::unkeyed());
            let pump = Pump::start(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
            let first = pump.mute_epoch().unwrap();
            let peer = tokio::spawn(run_pcm(f.remote));
            let now = now_ns();
            let expires = now + 80_000_000;
            assert!(
                f.events
                    .send(
                        now,
                        Event {
                            kind: EventKind::RemoteKey(true),
                            token: 1,
                            expires
                        }
                    )
                    .unwrap()
            );
            assert!(
                f.microphone
                    .publish_received(now, 0, expires, now, &[0.375; 480])
                    .unwrap()
            );
            toggle();
            assert!(pump.muted());
            assert!(pump.mute_epoch().is_none());
            toggle();
            assert!(!pump.muted());
            assert_ne!(pump.mute_epoch(), Some(first));
            sleep(Duration::from_millis(25)).await;
            assert_eq!(observer.signals().pcm_epoch(), 0);
            assert!(!observer.signals().radio_keyed());
            assert!(pump.active());
            sleep(Duration::from_millis(90)).await;
            let fresh = pump.mute_epoch();
            let now = now_ns();
            let expires = now + 80_000_000;
            assert!(
                f.events
                    .send(
                        now,
                        Event {
                            kind: EventKind::RemoteKey(true),
                            token: 2,
                            expires
                        }
                    )
                    .unwrap()
            );
            assert!(
                f.microphone
                    .publish_received(now, 480, expires, now, &[0.125; 480])
                    .unwrap()
            );
            until(|| observer.signals().radio_keyed()).await;
            assert!(
                f.events
                    .send(
                        now,
                        Event {
                            kind: EventKind::RemoteKey(false),
                            token: 3,
                            expires
                        }
                    )
                    .unwrap()
            );
            until(|| !observer.signals().radio_keyed()).await;
            assert_eq!(keys.key(), Some(false));
            assert_eq!(pump.mute_epoch(), fresh);
            assert_eq!(observer.signals().pcm_epoch(), 1);
            drop(pump);
            peer.abort();
        });
    assert!(host.fixture_stop(20));
}

#[tokio::test]
async fn local_rejection_and_private_graph_changes_cannot_be_reversed_by_queued_pcm() {
    let f = fixture();
    f.endpoint.ingress.signals().end();
    assert!(Pump::start(f.endpoint, f.station, &f.grant, None).is_err());
    let mut f = fixture();
    f.grant.rate = 8000;
    assert!(Pump::start(f.endpoint, f.station, &f.grant, None).is_err());
    let mut f = fixture();
    let mut rx = f.remote.open_scheduled_receive().unwrap();
    let epoch = f.endpoint.isolation.clone();
    let clock = f.endpoint.clock.clone();
    let owner = f.endpoint.ingress.signals().reply_target();
    let (mut path, local) = Path::prepare(f.endpoint, f.station, &f.grant, None).unwrap();
    let owner_task = tokio::spawn(run_pcm(local));
    let peer = tokio::spawn(run_pcm(f.remote));
    let old = AudioSpan {
        source_start: 0,
        stream: clock.stream(),
        burst: 1,
        generation: 1,
        born_ns: Some(clock.now_ns() + 500_000_000),
    };
    assert_eq!(f.outbound.write(old, &[0.25; 480]), 0);
    clock.restart();
    let guard = epoch.hold().unwrap();
    let current = AudioSpan {
        source_start: 480,
        stream: clock.stream(),
        born_ns: Some(clock.now_ns()),
        ..old
    };
    assert_eq!(f.outbound.write(current, &[0.5; 480]), 0);
    assert!(!Path::current(
        &path.endpoint,
        current.stream,
        epoch.epoch()
    ));
    path.send(now_ns()).unwrap();
    assert!(read_scheduled(&mut rx).is_none());
    drop(guard);
    owner.close_webrtc_session();
    path.run_ordered(None).await.unwrap();
    owner_task.abort();
    peer.abort();

    // An independent admitted route starts with epoch zero. The public producer
    // deliberately cannot manufacture the old isolated route's epoch.
    let mut f = fixture();
    let mut rx = f.remote.open_scheduled_receive().unwrap();
    let epoch = f.endpoint.isolation.clone();
    let clock = f.endpoint.clock.clone();
    let owner = f.endpoint.ingress.signals().reply_target();
    let (mut path, local) = Path::prepare(f.endpoint, f.station, &f.grant, None).unwrap();
    let owner_task = tokio::spawn(run_pcm(local));
    let peer = tokio::spawn(run_pcm(f.remote));
    assert_eq!(epoch.epoch(), 0);
    let current = AudioSpan {
        stream: clock.stream(),
        born_ns: Some(clock.now_ns()),
        ..current
    };
    // Do not pull a future span forward. Feed four complete records in a
    // single turn so the third sees backpressure on the two-slot IPC ring.
    let due = clock.now_ns() + 25_000_000;
    for i in 0..4 {
        let live = AudioSpan {
            source_start: 960 + i * 480,
            born_ns: Some(due),
            ..current
        };
        assert_eq!(f.outbound.write(live, &[0.375; 480]), 0);
    }
    path.send(now_ns()).unwrap();
    assert_eq!(
        path.endpoint.egress.peek_span().unwrap().span.source_start,
        960
    );
    until(|| clock.now_ns() >= due).await;
    path.send(now_ns()).unwrap();
    let mut result = vec![];
    until(|| {
        result.extend(read_scheduled(&mut rx));
        result.len() == 2
    })
    .await;
    path.send(now_ns()).unwrap();
    until(|| {
        result.extend(read_scheduled(&mut rx));
        result.len() == 3
    })
    .await;
    assert!(clock.now_ns() >= due);
    assert_eq!(
        result
            .iter()
            .map(|block| (block.position, block.reset))
            .collect::<Vec<_>>(),
        [(960, true), (1440, false), (2400, true)]
    );
    // A malformed backwards source cursor closes only its descriptor.
    assert_eq!(f.outbound.write(current, &[0.1; 480]), 0);
    assert!(path.send(now_ns()).is_err());
    owner.close_webrtc_session();
    assert!(!Path::current(
        &path.endpoint,
        clock.stream(),
        epoch.epoch()
    ));
    path.run_ordered(None).await.unwrap();
    owner_task.abort();
    peer.abort();
}

#[tokio::test]
async fn accepted_prefix_gaps_and_expired_talk_do_not_rebase_the_next_source() {
    let mut f = fixture();
    let observer = f.endpoint.ingress.observer();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let pump = Pump::start(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    for (token, position) in [(1, 0), (2, 480), (3, 10_320)] {
        let now = now_ns();
        let expires = now + 95_000_000;
        assert!(
            f.events
                .send(
                    now,
                    Event {
                        kind: EventKind::RemoteKey(true),
                        token,
                        expires
                    }
                )
                .unwrap()
        );
        assert!(
            f.microphone
                .publish_received(now, position, expires, now, &[0.25; 240])
                .unwrap()
        );
        if token != 3 {
            until(|| observer.signals().pcm_epoch() == token).await;
        }
    }
    until(|| !observer.signals().radio_keyed()).await;
    assert_eq!(keys.key(), Some(false));
    assert_eq!(observer.signals().pcm_epoch(), 2);
    assert_eq!(f.inbound.observe().unwrap().available_samples, 720);
    assert!(pump.active());
    peer.abort();
}

#[tokio::test]
async fn a_blocked_station_ring_retries_only_the_unaccepted_gap_and_pcm_prefix() {
    let mut f = fixture();
    let owner = f.endpoint.ingress.observer();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let pump = Pump::start(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    let capacity = owner.observe().unwrap().capacity_samples;
    let target = capacity - 256;
    let mut position = 0;
    let mut token = 0;
    let mut offer = |position, frames| {
        token += 1;
        let now = now_ns();
        let expires = now + 100_000_000;
        assert!(
            f.events
                .send(
                    now,
                    Event {
                        kind: EventKind::RemoteKey(true),
                        token,
                        expires
                    }
                )
                .unwrap()
        );
        assert!(
            f.microphone
                .publish_received(now, position, expires, now, &[0.25; 960][..frames])
                .unwrap()
        );
    };
    while position < target {
        let frames = (target - position).min(960);
        offer(position, frames as usize);
        position += frames;
        until(|| owner.observe().unwrap().available_samples == position).await;
    }
    let before = owner.signals().pcm_epoch();
    offer(position + 480, 960);
    until(|| owner.observe().unwrap().available_samples == capacity).await;
    assert_eq!(owner.signals().pcm_epoch(), before);
    assert!(f.inbound.render(&mut [0.; 640]).unwrap() > 0);
    let released = capacity - owner.observe().unwrap().available_samples;
    until(|| owner.signals().pcm_epoch() == before + 1).await;
    assert_eq!(owner.observe().unwrap().available_samples, capacity);
    // Leave the ring full for another attempt. No second publication
    // or cursor advance may occur until the native consumer returns credit.
    sleep(Duration::from_millis(6)).await;
    assert_eq!(owner.signals().pcm_epoch(), before + 1);
    assert!(f.inbound.render(&mut [0.; 960]).unwrap() > 0);
    let total_released = released + capacity - owner.observe().unwrap().available_samples;
    until(|| owner.signals().pcm_epoch() == before + 2).await;
    assert_eq!(
        owner.observe().unwrap().available_samples,
        position + 480 + 960 - total_released
    );
    assert!(pump.active());
    assert_eq!(keys.key(), Some(true));
    drop(pump);
    assert_eq!(keys.key(), Some(false));
    peer.abort();
}

#[tokio::test]
async fn each_uplink_publication_needs_its_own_matching_key_within_the_talk_window() {
    let mut f = fixture();
    let observer = f.endpoint.ingress.observer();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let pump = Pump::start(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    let now = now_ns();
    let expires = now + 90_000_000;
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 1,
                    expires
                }
            )
            .unwrap()
    );
    for position in [0, 240] {
        assert!(
            f.microphone
                .publish_received(now, position, expires, now, &[0.25; 240])
                .unwrap()
        );
    }
    until(|| observer.signals().radio_keyed()).await;
    sleep(Duration::from_millis(8)).await;
    assert_eq!(observer.observe().unwrap().available_samples, 240);
    let now = now_ns();
    let expires = now + 500_000_000;
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 2,
                    expires
                }
            )
            .unwrap()
    );
    assert!(
        f.microphone
            .publish_received(now, 480, expires, now, &[0.25; 240])
            .unwrap()
    );
    until(|| !observer.signals().radio_keyed()).await;
    assert_eq!(observer.signals().pcm_epoch(), 1);
    assert!(pump.active());
    peer.abort();
}

#[tokio::test]
async fn a_station_revoke_during_publication_fences_every_retained_sample() {
    let f = fixture();
    let dead = fixture();
    drop(dead.station.0);
    assert!(Pump::start(f.endpoint, (f.station.0, dead.station.1), &f.grant, None).is_err());
    let mut f = fixture();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (mut path, worker) =
        Path::prepare(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
    let signals = path.endpoint.ingress.observer();
    assert_eq!(path.write(&[0.25; 480], 0).unwrap(), 0);
    let owner = tokio::spawn(run_pcm(worker));
    let peer = tokio::spawn(run_pcm(f.remote));
    let now = now_ns();
    let deadline = now + 80_000_000;
    assert!(
        f.microphone
            .publish_received(now, 0, deadline, now, &[0.25; 480])
            .unwrap()
    );
    until(|| {
        path.retained = path
            .audio
            .receive_with_origin(now_ns())
            .unwrap()
            .map(|block| (OwnedSpan::copy(block), 0));
        path.retained.is_some()
    })
    .await;
    let guard = path.endpoint.isolation.hold().unwrap();
    path.confirm(deadline, now, &keys);
    assert!(path.retained.is_none());
    assert!(!path.allowed(deadline));
    assert_eq!(keys.key(), Some(false));
    assert!(!signals.signals().radio_keyed());
    drop(guard);
    path.receive(now_ns(), &keys).unwrap();
    signals.signals().end();
    assert!(!path.allowed(deadline));
    owner.abort();
    peer.abort();

    let f = fixture();
    let (mut path, worker) = Path::prepare(f.endpoint, f.station, &f.grant, None).unwrap();
    drop(worker);
    path.run_ordered(None).await.unwrap();
}

#[tokio::test]
async fn parking_a_redirect_quiesces_pcm_without_signaling_a_transport_loss() {
    let mut f = fixture();
    let mut rx = f.remote.open_scheduled_receive().unwrap();
    let clock = f.endpoint.clock.clone();
    let pump = Pump::start(f.endpoint, f.station, &f.grant, None).unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    pump.park();
    assert!(!pump.active());
    assert_eq!(
        f.outbound.write(
            AudioSpan {
                generation: 1,
                stream: clock.stream(),
                born_ns: Some(clock.now_ns()),
                ..Default::default()
            },
            &[0.25; 480]
        ),
        0
    );
    sleep(Duration::from_millis(10)).await;
    assert!(read_scheduled(&mut rx).is_none());
    assert!(!peer.is_finished());
    drop(pump);
    until(|| peer.is_finished()).await;
}

#[tokio::test]
async fn retained_pcm_cannot_publish_after_its_original_deadline() {
    let mut f = fixture();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (mut path, worker) =
        Path::prepare(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
    let owner = tokio::spawn(run_pcm(worker));
    let peer = tokio::spawn(run_pcm(f.remote));
    let now = now_ns();
    let deadline = now + 80_000_000;
    assert!(
        f.microphone
            .publish_received(now, 0, deadline, now, &[0.25; 480])
            .unwrap()
    );
    until(|| {
        path.retained = path
            .audio
            .receive_with_origin(now_ns())
            .unwrap()
            .map(|block| (OwnedSpan::copy(block), 120));
        path.retained.is_some()
    })
    .await;
    until(|| now_ns() >= deadline).await;
    path.receive(now_ns(), &keys).unwrap();
    assert!(path.retained.is_none());
    assert_eq!(keys.key(), Some(false));
    assert_eq!(path.endpoint.ingress.signals().pcm_epoch(), 0);
    owner.abort();
    peer.abort();
}

struct TestScheduled {
    position: u64,
    expires: u64,
    reset: bool,
    pcm: Vec<f32>,
}

impl TestScheduled {
    fn samples(&self) -> &[f32] {
        &self.pcm
    }
}

fn read_scheduled(receiver: &mut ScheduledReceive) -> Option<TestScheduled> {
    receiver
        .receive(now_ns())
        .unwrap()
        .map(|(_, span)| TestScheduled {
            position: span.position,
            expires: span.expires,
            reset: span.reset,
            pcm: span.samples.to_vec(),
        })
}

enum OrderedCase {
    Rearm,
    GraphRelease,
    GraphEof,
    PcmFirst,
    PcmThenRelease,
    Partial,
    NoProof,
}

fn check_graph_tail(
    input: InboundConsumer,
    output: LinkAudioProducer,
    admitted: Arc<AtomicBool>,
    isolation: Arc<rpt_advanced_core::link::MediaIsolation>,
    owner: &crate::link::ring::InboundObserver,
    before: u64,
) {
    use crate::{link::ring::FinishState, services::ProcessedPeer};
    use rpt_advanced_core::{
        controller::{ControllerSettings, CourtesySettings, NodeController},
        link::{AudioPeer, LinkAudio, SourcePosition},
    };

    let capacity = owner.observe().unwrap().capacity_samples;
    let (accepted, token, state) = owner.test_finite_prefix();
    assert_eq!(accepted, capacity);
    assert_eq!(state, FinishState::Pending);
    let input = ProcessedPeer::new(input).with_native_ingress();
    let reply = owner.signals().reply_target();
    let peer = AudioPeer::for_application(&reply, true, admitted, input, output, 960).unwrap();
    let (graph, mut dispatcher) = LinkAudio::new(vec![peer], 960).unwrap();
    let mut graph = graph.with_media_isolation(&mut dispatcher, isolation);
    let (mut station, _) = NodeController::new(
        ControllerSettings {
            hang_ms: 0,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();

    // Run through the first empty callback before yielding to the owner. This
    // checks the graph's decision while the previous key snapshot is still set.
    let mut drained = false;
    for block in 0..(capacity / 960 + 4) {
        assert!(owner.signals().radio_keyed());
        let mut rf = [0.; 960];
        let source = SourcePosition {
            sample: block * 960,
            ..SourcePosition::default()
        };
        let keyed = graph.process(&mut station, false, &mut rf, source).unwrap();
        let (cursor, current, state) = owner.test_finite_prefix();
        assert_eq!((cursor, current), (accepted, token));
        assert_eq!(owner.signals().pcm_epoch(), before);
        assert_eq!(keyed, !drained, "unexpected PTT at callback {block}");
        if drained {
            assert_eq!(state, FinishState::Drained);
            assert!(rf.iter().all(|sample| *sample == 0.0));
            return;
        }
        assert!(
            rf.iter().all(|sample| *sample < 0.60),
            "late marker escaped"
        );
        match state {
            FinishState::Pending => {}
            FinishState::Drained => {
                assert!(rf.iter().any(|sample| *sample < -0.10), "last marker lost");
                drained = true;
            }
            other => panic!("unexpected graph finish state {other:?}"),
        }
    }
    panic!("finite graph did not reach the first empty callback");
}

#[tokio::test]
async fn ordered_release_fences_full_pcm_and_rearms_the_same_attachment() {
    check_ordered_case(OrderedCase::Rearm).await;
}

#[tokio::test]
async fn ordered_release_drains_only_admitted_pcm_through_the_product_graph() {
    check_ordered_case(OrderedCase::GraphRelease).await;
}

#[tokio::test]
async fn release_channel_eof_drains_only_admitted_pcm_through_the_product_graph() {
    check_ordered_case(OrderedCase::GraphEof).await;
}

#[tokio::test]
async fn pcm_exit_first_stops_intake_until_release_eof_confirms_the_tail() {
    check_ordered_case(OrderedCase::PcmFirst).await;
}

#[tokio::test]
async fn pcm_exit_does_not_confirm_a_partial_release_or_an_open_sideband() {
    check_ordered_case(OrderedCase::Partial).await;
    check_ordered_case(OrderedCase::NoProof).await;
}

async fn check_ordered_case(case: OrderedCase) {
    use rpt_advanced_core::link::PeerInput;
    use tokio::io::AsyncWriteExt;

    let mut f = fixture();
    let owner = f.endpoint.ingress.observer();
    let admitted = f.endpoint.test_playout_admission();
    let isolation = Arc::clone(&f.endpoint.isolation);
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (station_release, mut provider_release) = tokio::net::UnixStream::pair().unwrap();
    let pump = Pump::start_ordered(
        f.endpoint,
        f.station,
        &f.grant,
        Some(keys.clone()),
        Some(station_release),
    )
    .unwrap();
    let mut peer = tokio::spawn(run_pcm(f.remote));
    let capacity = owner.observe().unwrap().capacity_samples;
    let mut position = 0;
    let mut token = 0;
    let mut offer = |position, frames, token, tone| {
        let now = now_ns();
        let expires = now + 100_000_000;
        let pcm = f
            .microphone
            .publish_received(now, position, expires, now, &[tone; 960][..frames])
            .unwrap();
        let keyed = if pcm {
            f.events
                .send(
                    now,
                    Event {
                        kind: EventKind::RemoteKey(true),
                        token,
                        expires,
                    },
                )
                .unwrap()
        } else {
            false
        };
        (pcm, keyed)
    };
    while position < capacity {
        let frames = (capacity - position).min(960);
        token += 1;
        let marker = if position + frames == capacity {
            -0.65
        } else {
            0.25
        };
        assert_eq!(
            offer(position, frames as usize, token, marker),
            (true, true)
        );
        position += frames;
        until(|| owner.observe().unwrap().available_samples == position).await;
    }
    assert!(owner.signals().radio_keyed());
    let accepted_epoch = owner.signals().pcm_epoch();
    let mut queued_late_pair = false;
    // Leave the actual station ring unread and also saturate ordered PCM
    // submission. No key-off is ever sent on the lossy media-events queue.
    let mut full = false;
    for _ in 0..128 {
        token += 1;
        let (pcm, keyed) = offer(position, 960, token, 0.75);
        queued_late_pair |= pcm && keyed;
        if !pcm {
            full = true;
            break;
        }
        position += 960;
    }
    assert!(full);
    assert_eq!(owner.observe().unwrap().available_samples, capacity);
    let before = owner.signals().pcm_epoch();
    if matches!(
        case,
        OrderedCase::PcmFirst
            | OrderedCase::PcmThenRelease
            | OrderedCase::Partial
            | OrderedCase::NoProof
    ) {
        peer.abort();
        let _ = (&mut peer).await;
        until(|| {
            pump.owner
                .confirming
                .load(std::sync::atomic::Ordering::Acquire)
                || !pump.active()
        })
        .await;
        assert!(
            pump.active() && owner.signals().radio_keyed(),
            "PCM loss retired the accepted prefix before the release decision"
        );
        assert_eq!(owner.signals().pcm_epoch(), before);
        assert_eq!(f.inbound.finite_playout(), None);
        assert!(!pump.transport_draining());
        let mut extension = f.grant.clone();
        extension.expires += 1_000_000_000;
        assert!(pump.renew(&extension).is_err());
        if matches!(case, OrderedCase::Partial | OrderedCase::NoProof) {
            if matches!(case, OrderedCase::Partial) {
                provider_release.write_all(&[0]).await.unwrap();
                drop(provider_release);
            }
            timeout(Duration::from_secs(2), async {
                while !owner.signals().ended() {
                    sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(owner.signals().pcm_epoch(), before);
            assert_eq!(f.inbound.finite_playout(), None);
            assert!(!owner.signals().radio_keyed());
            assert!(!pump.active());
            return;
        }
    }
    let provider_release = if matches!(case, OrderedCase::GraphEof | OrderedCase::PcmFirst) {
        drop(provider_release);
        None
    } else {
        let release = HardRelease {
            serial: 1,
            key_floor: token,
            pcm_floor: position,
        };
        provider_release.write_all(&release.encode()).await.unwrap();
        Some(provider_release)
    };
    timeout(Duration::from_millis(250), async {
        until(|| f.inbound.finite_playout().is_some() || !owner.signals().radio_keyed()).await;
    })
    .await
    .unwrap();
    assert_eq!(
        f.inbound.finite_playout(),
        Some(true),
        "ordered PTT release must leave admitted audio pending, not immediately revoke it"
    );
    assert_eq!(owner.observe().unwrap().available_samples, capacity);
    assert_eq!(keys.key(), Some(true));
    assert!(pump.active());
    if !matches!(case, OrderedCase::Rearm) {
        assert!(queued_late_pair);
        assert_eq!(before, accepted_epoch);
        let eof = matches!(
            case,
            OrderedCase::GraphEof | OrderedCase::PcmFirst | OrderedCase::PcmThenRelease
        );
        assert_eq!(pump.transport_draining(), eof);
        let _attachments = if eof {
            use super::super::attachments::tests::reconcile_confirmed_drain;
            Some(reconcile_confirmed_drain(pump, f.grant, keys.clone()).await)
        } else {
            None
        };
        check_graph_tail(f.inbound, f.outbound, admitted, isolation, &owner, before);
        if eof {
            until(|| owner.signals().ended()).await;
        } else {
            timeout(
                Duration::from_millis(250),
                until(|| !owner.signals().radio_keyed()),
            )
            .await
            .unwrap();
        }
        assert_eq!(owner.signals().ended(), eof);
        assert_eq!(keys.key(), Some(false));
        assert_eq!(owner.signals().pcm_epoch(), before);
        peer.abort();
        return;
    }

    let mut drain = [0.; 960];
    let mut heard_final_marker = false;
    for _ in 0..(capacity / 960 + 4) {
        assert!(
            owner.signals().radio_keyed(),
            "last drained block must play while keyed"
        );
        f.inbound.render(&mut drain).unwrap();
        heard_final_marker |= drain.iter().any(|sample| *sample < -0.10);
        if f.inbound.finite_playout() == Some(false) {
            break;
        }
    }
    assert!(
        heard_final_marker,
        "the last admitted marker must reach playout"
    );
    assert_eq!(f.inbound.finite_playout(), Some(false));
    timeout(
        Duration::from_millis(250),
        until(|| !owner.signals().radio_keyed()),
    )
    .await
    .unwrap();
    assert_eq!(keys.key(), Some(false));
    assert_eq!(owner.signals().pcm_epoch(), before);
    // Only a newer position and key token may reassert this same live pump.
    token += 1;
    timeout(Duration::from_millis(250), async {
        // A full SDK queue still advances the source cursor on a failed offer.
        position += 960;
        let mut cadence = tokio::time::interval(Duration::from_millis(10));
        let mut accepted_pair = false;
        while !owner.signals().radio_keyed() {
            cadence.tick().await;
            accepted_pair |= offer(position, 480, token, 0.4) == (true, true);
            position += 480;
            token += 1;
        }
        assert!(accepted_pair);
    })
    .await
    .unwrap();
    assert_eq!(keys.key(), Some(true));
    assert!(owner.observe().unwrap().available_samples > 0);
    drop(provider_release);
    timeout(Duration::from_millis(250), async {
        until(|| f.inbound.finite_playout().is_some() || !pump.active()).await;
    })
    .await
    .unwrap();
    assert_eq!(
        f.inbound.finite_playout(),
        Some(true),
        "confirmed EOF must preserve already admitted PCM"
    );
    assert!(owner.signals().radio_keyed());
    let attachments =
        super::super::attachments::tests::reconcile_confirmed_drain(pump, f.grant, keys.clone())
            .await;
    let mut saw_fresh_audio = false;
    for _ in 0..(capacity / 960 + 4) {
        assert!(owner.signals().radio_keyed());
        f.inbound.render(&mut drain).unwrap();
        saw_fresh_audio |= drain.iter().any(|sample| *sample > 0.10);
        if f.inbound.finite_playout() == Some(false) {
            break;
        }
    }
    assert!(saw_fresh_audio);
    assert_eq!(f.inbound.finite_playout(), Some(false));
    until(|| owner.signals().ended()).await;
    assert_eq!(keys.key(), Some(false));
    drop(attachments);
    peer.abort();
}

#[test]
fn authenticated_parent_eof_owns_admitted_tail_until_render_but_partial_reply_hard_cuts() {
    use super::super::{
        attachments::tests::with_station, dispatcher::tests::retire_test_parent_with_tail,
    };
    use rpt_advanced_core::link::PeerInput;
    use std::sync::atomic::Ordering;

    with_station(|station| async move {
        for (partial, idle) in [(false, true), (false, false), (true, false)] {
            let mut f = fixture();
            let owner = f.endpoint.ingress.observer();
            let keys = Arc::new(ReceiveStatus::unkeyed());
            // Keep the child open through the end; erase ambiguity about
            // whether independent child EOF won the select instead.
            let (station_child, worker_child) = tokio::net::UnixStream::pair().unwrap();
            let pump = Pump::start_ordered(
                f.endpoint,
                f.station,
                &f.grant,
                Some(keys.clone()),
                Some(station_child),
            )
            .unwrap();
            let peer = tokio::spawn(run_pcm(f.remote));
            // Prove the same native producer/converter has rendered before
            // sealing a fresh paced tail. A cold one-block burst is a separate
            // finite-ring question, not proof of parent owner loss.
            let mut cadence = tokio::time::interval(Duration::from_millis(10));
            let mut position = 0;
            let mut token = 1;
            let mut warmed = false;
            let mut last_deadline = 0;
            for slot in 0..18 {
                cadence.tick().await;
                let previous = owner.signals().pcm_epoch();
                let now = now_ns();
                let expiry = now + 80_000_000;
                last_deadline = expiry;
                assert!(
                    f.events
                        .send(
                            now,
                            Event {
                                kind: EventKind::RemoteKey(true),
                                token,
                                expires: expiry,
                            }
                        )
                        .unwrap()
                );
                let marker = if slot < 12 { 0.04 } else { 0.4 };
                assert!(
                    f.microphone
                        .publish_received(now, position, expiry, now, &[marker; 480])
                        .unwrap()
                );
                until(|| owner.signals().pcm_epoch() > previous).await;
                position += 480;
                token += 1;
                if slot < 12 {
                    let mut prime = [0.; 480];
                    let count = f.inbound.render(&mut prime).unwrap();
                    warmed |= count != 0 && prime.iter().any(|sample| *sample > 0.01);
                }
            }
            assert!(warmed, "native PCM did not prime before parent EOF");
            assert!(owner.signals().radio_keyed());
            assert!(owner.observe().unwrap().available_samples >= 480);
            let epoch_witness = || {
                (
                    now_ns(),
                    owner.signals().receive_epoch(),
                    owner.signals().pcm_receive_epoch(),
                )
            };
            let accepted = owner.signals().pcm_epoch();
            if !partial {
                // Exercise a native post-deadline read before the parent closes,
                // leaving a residual FIFO for the authenticated finite seal.
                until(|| now_ns() >= last_deadline).await;
                assert!(owner.signals().radio_keyed());
                assert_eq!(f.inbound.finite_playout(), None);
                // The FIFO can still contain the lower-level priming marker
                // (0.04) ahead of the distinct 0.4 marker reserved for after EOF.
                let mut audible = false;
                let mut witness = Vec::with_capacity(3);
                for _ in 0..3 {
                    let before = owner.observe().unwrap().available_samples;
                    if before <= 480 {
                        break; // Leave the final block for the authenticated finite seal.
                    }
                    let mut samples = [0.0; 480];
                    let count = f.inbound.render_admitted_tail(&mut samples).unwrap();
                    let native = f.inbound.test_timed_native_real_count();
                    let after = owner.observe().unwrap().available_samples;
                    let peak = samples.iter().copied().fold(0.0_f32, f32::max);
                    witness.push((before, count, native, after, peak));
                    if count != 0 && peak > 0.01 {
                        audible = true;
                        break;
                    }
                }
                assert!(
                    audible,
                    "accepted PCM was lost before clean parent EOF; epochs={:?}, (before, admitted, native, after, peak)={witness:?}",
                    epoch_witness(),
                );
                assert!(owner.observe().unwrap().available_samples > 0);
                assert_eq!(owner.signals().pcm_epoch(), accepted);
            }
            let before_parent = epoch_witness();
            let (closed, supervisor) =
                retire_test_parent_with_tail(&station, pump, f.grant, keys.clone(), partial, idle)
                    .await;
            if partial {
                assert!(closed.load(Ordering::Acquire));
                assert!(owner.signals().ended());
                assert_eq!(keys.key(), Some(false));
                assert_eq!(f.inbound.finite_playout(), None);
            } else {
                until(|| f.inbound.finite_playout().is_some()).await;
                assert_eq!(f.inbound.finite_playout(), Some(true));
                let after_seal = epoch_witness();
                assert!(!closed.load(Ordering::Acquire));
                // Late transport data cannot become locally admitted after
                // the parent moved the owner to finite playback.
                let now = now_ns();
                let expiry = now + 80_000_000;
                let _ = f
                    .events
                    .send(
                        now,
                        Event {
                            kind: EventKind::RemoteKey(true),
                            token,
                            expires: expiry,
                        },
                    )
                    .unwrap();
                let _ = f
                    .microphone
                    .publish_received(now, position, expiry, now, &[-0.8; 960])
                    .unwrap();
                assert_eq!(owner.signals().pcm_epoch(), accepted);
                let mut heard_tail = false;
                let mut out = [0.; 960];
                let mut witness = Vec::new();
                for _ in 0..8 {
                    assert!(
                        owner.signals().radio_keyed(),
                        "last accepted output must remain keyed"
                    );
                    let before = owner.observe().unwrap().available_samples;
                    let count = f.inbound.render(&mut out).unwrap();
                    let native_real =
                        rpt_advanced_core::link::PeerInput::native_real_count(&f.inbound, count);
                    let after = owner.observe().unwrap().available_samples;
                    let max = out.iter().copied().fold(0.0_f32, f32::max);
                    let min = out.iter().copied().fold(0.0_f32, f32::min);
                    witness.push((
                        before,
                        count,
                        native_real,
                        after,
                        min,
                        max,
                        f.inbound.finite_playout(),
                    ));
                    heard_tail |= max > 0.1;
                    assert!(
                        !out.iter().any(|sample| *sample < -0.6),
                        "sealed-late marker escaped"
                    );
                    if f.inbound.finite_playout() == Some(false) {
                        break;
                    }
                }
                assert!(
                    heard_tail,
                    "kernel_ns/receive_epoch/pcm_epoch before={before_parent:?} after_seal={after_seal:?} after_render={:?} last_sample_expiry={last_deadline}; available/count/native_real/remaining/min/max/pending: {witness:?}",
                    epoch_witness()
                );
                assert_eq!(f.inbound.finite_playout(), Some(false), "{witness:?}");
                until(|| closed.load(Ordering::Acquire)).await;
                assert_eq!(keys.key(), Some(false));
                assert_eq!(owner.signals().pcm_epoch(), accepted);
            }
            drop(worker_child);
            peer.abort();
            timeout(Duration::from_secs(1), supervisor)
                .await
                .unwrap()
                .unwrap();
        }
    });
}

#[tokio::test]
async fn a_complete_release_after_pcm_loss_still_drains_the_accepted_prefix() {
    check_ordered_case(OrderedCase::PcmThenRelease).await;
}

#[tokio::test]
async fn uplink_requires_an_ordered_sideband_and_parent_drain_cannot_renew() {
    let f = fixture();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    assert!(
        Pump::start_ordered(f.endpoint, f.station, &f.grant, Some(keys.clone()), None).is_err()
    );
    let f = fixture();
    let (side, _other) = tokio::net::UnixStream::pair().unwrap();
    assert!(Pump::start_ordered(f.endpoint, f.station, &f.grant, None, Some(side)).is_err());

    let f = fixture();
    let listener = Pump::start(f.endpoint, f.station, &f.grant, None).unwrap();
    assert!(!listener.seal_parent_eof(f.grant.expires));
    let f = fixture();
    let pump = Pump::start(f.endpoint, f.station, &f.grant, Some(keys)).unwrap();
    assert!(!pump.seal_parent_eof(now_ns()));
    assert!(!pump.transport_draining());
    assert!(pump.seal_parent_eof(f.grant.expires));
    let mut next = f.grant.clone();
    next.expires += super::SILENT_LOSS;
    assert!(pump.seal_parent_eof(next.expires));
    assert_eq!(
        pump.owner
            .transport_drain_until
            .load(std::sync::atomic::Ordering::Acquire),
        f.grant.expires
    );
    assert!(pump.renew(&next).is_err());
    pump.park();
    assert!(!pump.seal_parent_eof(next.expires));
    assert!(!pump.transport_draining());
}

#[test]
fn only_closed_transports_can_confirm_a_frame_boundary_disconnect() {
    use std::io::ErrorKind;

    for kind in [
        ErrorKind::UnexpectedEof,
        ErrorKind::BrokenPipe,
        ErrorKind::ConnectionReset,
        ErrorKind::ConnectionAborted,
    ] {
        assert!(super::transport_closed(&kind.into()));
    }
    for kind in [
        ErrorKind::Interrupted,
        ErrorKind::TimedOut,
        ErrorKind::WouldBlock,
    ] {
        assert!(!super::transport_closed(&kind.into()));
    }
}

#[tokio::test]
async fn release_serial_and_both_floors_must_advance_monotonically() {
    let f = fixture();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (mut path, _worker) = Path::prepare(f.endpoint, f.station, &f.grant, Some(keys)).unwrap();
    for (serial, key_floor, pcm_floor) in [(1, 2, 480), (1, 3, 960), (2, 1, 960), (2, 3, 240)] {
        let result = path.ordered_release(HardRelease {
            serial,
            key_floor,
            pcm_floor,
        });
        assert_eq!(
            result.is_ok(),
            (serial, key_floor, pcm_floor) == (1, 2, 480)
        );
        assert_eq!(
            (
                path.release_serial,
                path.release_key_floor,
                path.release_pcm_floor
            ),
            (1, 2, 480)
        );
    }
    assert!(!path.endpoint.ingress.signals().radio_keyed());
}

// A retained span already consumed its matching permit. Retry it with the
// original birth, including the no-birth case used for concealed samples.
fn retained(position: u64, expires: u64, origin: Option<u64>) -> (OwnedSpan, usize) {
    (
        OwnedSpan {
            position,
            expires,
            original_rx_ns: origin,
            frames: 240,
            pcm: [0.25; super::FRAMES],
        },
        0,
    )
}

#[tokio::test]
async fn concealed_audio_neither_starts_a_talk_nor_extends_the_silence_watchdog() {
    use rpt_advanced_core::link::PeerInput;

    for witnessed in [false, true] {
        let f = fixture();
        let keys = Arc::new(ReceiveStatus::unkeyed());
        let (mut path, _worker) =
            Path::prepare(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
        path.witness = witnessed.then(super::FixtureWitness::default);
        let now = now_ns();
        let expires = now + super::TALK_WINDOW;
        for origin in [None, Some(now + 1), Some(now - super::MAX_AGE)] {
            path.retained = Some(retained(0, expires, origin));
            path.receive(now, &keys).unwrap();
            assert_eq!(path.written, 0);
            assert_eq!(keys.key(), Some(false));
        }
        path.retained = Some(retained(0, expires, Some(now)));
        path.receive(now, &keys).unwrap();
        assert_eq!(keys.key(), Some(true));
        assert!(path.accepts_origin(expires - 1, None));
        assert!(!path.accepts_origin(expires, None));
        path.retained = Some(retained(240, expires, None));
        path.receive(now, &keys).unwrap();
        assert_eq!(path.written, 480);
        let cutoff = now + super::SILENT_LOSS;
        assert_eq!(path.watchdog_until, cutoff);
        path.receive(expires, &keys).unwrap();
        assert!(!path.accepts_origin(expires, Some(now)));
        assert_eq!(keys.key(), Some(true));
        path.receive(cutoff, &keys).unwrap();
        let token = path.finish_token.unwrap();
        assert_eq!(path.released_after_ns, cutoff);
        assert!(!path.accepts_origin(cutoff, Some(cutoff)));
        assert!(path.accepts_origin(cutoff + 1, Some(cutoff + 1)));
        assert_eq!(f.inbound.finite_playout(), Some(true));
        path.seal_tail().unwrap();
        assert_eq!(path.finish_token, Some(token));
        if let Some(w) = &path.witness {
            assert_eq!(w.denied_pcm, 3);
            assert_eq!(w.confirmations, 1);
            assert_eq!(w.active_key_expiries, 1);
            assert_eq!(w.accepted_frames, 480);
        }
    }
}

#[tokio::test]
async fn privacy_and_key_off_invalidate_pending_permits() {
    let mut f = fixture();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (mut path, worker) =
        Path::prepare(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
    path.witness = Some(super::FixtureWitness::default());
    let owner = tokio::spawn(run_pcm(worker));
    let peer = tokio::spawn(run_pcm(f.remote));
    let guard = path.endpoint.isolation.hold().unwrap();
    path.receive(now_ns(), &keys).unwrap();
    assert!(!path.locally_admitted());
    drop(guard);
    path.receive(now_ns(), &keys).unwrap();
    assert!(path.locally_admitted());
    assert_eq!(path.witness.as_ref().unwrap().local_epoch_changes, 2);
    for (token, keyed) in [(1, true), (2, false)] {
        let now = now_ns();
        assert!(
            f.events
                .send(
                    now,
                    Event {
                        kind: EventKind::RemoteKey(keyed),
                        token,
                        expires: now + 500_000_000,
                    },
                )
                .unwrap()
        );
        until(|| {
            path.receive(now_ns(), &keys).unwrap();
            let witness = path.witness.as_ref().unwrap();
            witness.denied_keys + witness.key_off == token
        })
        .await;
        assert_eq!(path.permits, [0; 2]);
        assert!(!path.endpoint.ingress.signals().radio_keyed());
    }
    let witness = path.witness.as_ref().unwrap();
    assert_eq!(witness.denied_keys, 1);
    assert_eq!(witness.key_off, 1);
    owner.abort();
    peer.abort();
}

#[tokio::test]
async fn pcm_exit_requires_a_live_authorized_key_or_a_previously_sealed_tail() {
    use std::future::ready;

    for cut in [
        "unordered",
        "revoked",
        "inactive",
        "unkeyed",
        "expired",
        "sealed",
    ] {
        let f = fixture();
        let keys = Arc::new(ReceiveStatus::unkeyed());
        let (mut path, worker) =
            Path::prepare(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
        let (side, _other) = tokio::net::UnixStream::pair().unwrap();
        let mut release = Some(side);
        let mut worker = Some(worker);
        match cut {
            "unordered" => release = None,
            "revoked" => path.endpoint.ingress.signals().end(),
            "inactive" => drop(worker.take()),
            "unkeyed" => {}
            "expired" => {
                let now = now_ns();
                path.retained = Some(retained(0, now + super::TALK_WINDOW, Some(now)));
                path.receive(now, &keys).unwrap();
                assert!(path.endpoint.ingress.signals().radio_keyed());
                path.watchdog_until = now.saturating_sub(1);
            }
            "sealed" => {
                let now = now_ns();
                path.retained = Some(retained(0, now + super::TALK_WINDOW, Some(now)));
                path.receive(now, &keys).unwrap();
                path.seal_tail().unwrap();
                assert!(path.poll_tail().unwrap());
            }
            _ => unreachable!(),
        }
        let result = path.run_ordered_with_pcm(release, ready(Ok(()))).await;
        assert_eq!(result, Ok(cut == "sealed"), "{cut}");
        assert_eq!(keys.key(), Some(matches!(cut, "sealed" | "expired")));
        if cut == "expired" {
            assert!(path.finish_token.is_none());
            path.owner.retire();
            assert_eq!(keys.key(), Some(false));
        }
    }
}

#[tokio::test]
async fn unkeyed_or_locally_retired_input_does_not_create_a_tail() {
    for retired in [false, true] {
        let f = fixture();
        let keys = Arc::new(ReceiveStatus::unkeyed());
        let (mut path, _worker) =
            Path::prepare(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
        if retired {
            path.endpoint.ingress.signals().end();
        }
        assert!(!path.endpoint.ingress.signals().radio_keyed());
        path.seal_tail().unwrap();
        assert!(path.finish_token.is_none());
        assert!(!path.poll_tail().unwrap());
        assert_eq!(keys.key(), Some(false));
    }
}

#[tokio::test]
async fn a_partial_release_cannot_be_completed_by_parent_eof_or_pcm_exit() {
    use tokio::io::AsyncWriteExt;

    for parent in [false, true] {
        let f = fixture();
        let keys = Arc::new(ReceiveStatus::unkeyed());
        let (mut path, _worker) =
            Path::prepare(f.endpoint, f.station, &f.grant, Some(keys)).unwrap();
        let (side, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let release = HardRelease {
            serial: 1,
            key_floor: 1,
            pcm_floor: 240,
        };
        peer.write_all(&release.encode()[..1]).await.unwrap();
        side.readable().await.unwrap();
        let owner = path.owner.clone();
        // The biased reader consumes all available bytes before polling PCM.
        let exit = async move {
            if parent {
                owner.parent_eof.notify_one();
                std::future::pending().await
            } else {
                Ok(())
            }
        };
        assert_eq!(
            timeout(
                Duration::from_secs(1),
                path.run_ordered_with_pcm(Some(side), exit)
            )
            .await
            .unwrap(),
            Ok(false)
        );
        assert_eq!(path.release_serial, 0);
        assert!(path.finish_token.is_none());
    }
}

#[tokio::test]
async fn failed_finish_token_or_receipt_never_acknowledges_a_played_tail() {
    use crate::link::ring::tests::failed_peer_finish_endpoints;
    use rpt_advanced_core::link::PeerInput;

    for reject_token in [true, false] {
        let mut f = fixture();
        (f.endpoint.ingress, f.inbound) = failed_peer_finish_endpoints(reject_token);
        let keys = Arc::new(ReceiveStatus::unkeyed());
        let observer = f.endpoint.ingress.observer();
        if reject_token {
            assert_eq!(f.endpoint.ingress.write(&[0.25; 480]), Ok(480));
            observer.signals().set_radio_keyed(true);
            let pump = Pump::start(f.endpoint, f.station, &f.grant, Some(keys)).unwrap();
            assert!(pump.seal_parent_eof(f.grant.expires));
            until(|| observer.signals().ended()).await;
            assert!(!pump.active());
            assert_eq!(f.inbound.finite_playout(), None);
        } else {
            let (mut path, _worker) =
                Path::prepare(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
            let now = now_ns();
            path.retained = Some(retained(0, now + super::TALK_WINDOW, Some(now)));
            path.receive(now, &keys).unwrap();
            path.seal_tail().unwrap();
            assert_eq!(path.poll_tail(), Err(()));
            assert!(path.finish_token.is_some());
        }
    }
}

#[tokio::test]
async fn parent_tails_remain_bound_to_the_installed_authorized_generation() {
    super::super::attachments::tests::check_tail_retirement(|| {
        let f = fixture();
        let keys = Arc::new(ReceiveStatus::unkeyed());
        let pump = Pump::start(f.endpoint, f.station, &f.grant, Some(keys.clone())).unwrap();
        (pump, f.grant, keys)
    });
}

#[tokio::test]
async fn a_parent_close_processed_past_its_deadline_cannot_seal_a_new_tail() {
    use rpt_advanced_core::link::PeerInput;

    let f = fixture();
    let observer = f.endpoint.ingress.observer();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let pump = Pump::start(f.endpoint, f.station, &f.grant, Some(keys)).unwrap();
    let deadline = now_ns() + 100_000_000;
    assert!(pump.seal_parent_eof(deadline));

    // The real deadline can expire before the scheduled owner next runs.
    // Preserve that deadline rather than beginning a fresh audio tail.
    std::thread::sleep(Duration::from_millis(120));
    assert!(now_ns() >= deadline);
    until(|| observer.signals().ended()).await;
    assert!(!pump.transport_draining());
    assert!(pump.renew(&f.grant).is_err());
    assert_eq!(f.inbound.finite_playout(), None);
}

#[tokio::test]
async fn orderly_release_eof_with_a_stalled_renderer_retires_at_the_original_lease_expiry() {
    use rpt_advanced_core::link::PeerInput;

    let mut f = fixture();
    let observer = f.endpoint.ingress.observer();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (station_release, provider_release) = tokio::net::UnixStream::pair().unwrap();
    let pump = Pump::start_ordered(
        f.endpoint,
        f.station,
        &f.grant,
        Some(keys.clone()),
        Some(station_release),
    )
    .unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    let now = now_ns();
    let expires = now + 100_000_000;
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 1,
                    expires,
                },
            )
            .unwrap()
    );
    assert!(
        f.microphone
            .publish_received(now, 0, expires, now, &[0.25; 480])
            .unwrap()
    );
    until(|| observer.signals().radio_keyed() && observer.signals().pcm_epoch() > 0).await;
    let accepted = observer.signals().pcm_epoch();
    drop(provider_release);
    until(|| f.inbound.finite_playout() == Some(true)).await;
    assert!(pump.transport_draining());
    assert!(observer.signals().radio_keyed());
    // A stalled renderer does not consume its finite token. The actual lease
    // clock must still retire the owner; no synthetic clock or token mutation.
    timeout(Duration::from_secs(4), async {
        while !observer.signals().ended() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(now_ns() >= f.grant.expires);
    assert!(!pump.active());
    assert!(!pump.transport_draining());
    assert_eq!(keys.key(), Some(false));
    assert_eq!(observer.signals().pcm_epoch(), accepted);
    peer.abort();
}

#[tokio::test]
async fn local_graph_pause_cancels_an_ordered_tail_without_retiring_the_worker() {
    use rpt_advanced_core::link::PeerInput;
    use tokio::io::AsyncWriteExt;

    let mut f = fixture();
    let observer = f.endpoint.ingress.observer();
    let isolation = f.endpoint.isolation.clone();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (station_release, mut provider_release) = tokio::net::UnixStream::pair().unwrap();
    let pump = Pump::start_ordered(
        f.endpoint,
        f.station,
        &f.grant,
        Some(keys.clone()),
        Some(station_release),
    )
    .unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    let now = now_ns();
    let expires = now + 80_000_000;
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 1,
                    expires,
                },
            )
            .unwrap()
    );
    assert!(
        f.microphone
            .publish_received(now, 0, expires, now, &[0.25; 480])
            .unwrap()
    );
    until(|| observer.signals().radio_keyed() && observer.signals().pcm_epoch() > 0).await;
    provider_release
        .write_all(
            &HardRelease {
                serial: 1,
                key_floor: 1,
                pcm_floor: 480,
            }
            .encode(),
        )
        .await
        .unwrap();
    until(|| f.inbound.finite_playout() == Some(true)).await;
    let accepted = observer.signals().pcm_epoch();
    assert!(observer.signals().radio_keyed());

    // A normal local graph pause interrupts a pending playout, not the
    // worker or its still-open ordered release stream.
    let paused = isolation.hold().unwrap();
    until(|| keys.key() == Some(false)).await;
    assert!(!observer.signals().radio_keyed());
    assert!(pump.active());
    assert!(!pump.transport_draining());
    let mut out = [0.; 480];
    f.inbound.render(&mut out).unwrap();
    assert!(out.iter().all(|sample| sample.abs() < 0.01));
    assert_eq!(observer.signals().pcm_epoch(), accepted);
    // The real graph keeps advancing the finite consumer while muted.
    // Continue at its 10 ms block cadence until the old tail is retired.
    timeout(Duration::from_secs(1), async {
        while f.inbound.finite_playout() == Some(true) {
            sleep(Duration::from_millis(10)).await;
            f.inbound.render(&mut out).unwrap();
            assert!(out.iter().all(|sample| sample.abs() < 0.01));
            assert_eq!(observer.signals().pcm_epoch(), accepted);
        }
    })
    .await
    .expect("muted finite tail did not retire");
    assert_eq!(f.inbound.finite_playout(), Some(false));

    drop(paused);
    // Wait for the real previous talk window to elapse before restarting.
    sleep(Duration::from_millis(120)).await;
    let now = now_ns();
    let expires = now + 80_000_000;
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 2,
                    expires,
                },
            )
            .unwrap()
    );
    assert!(
        f.microphone
            .publish_received(now, 480, expires, now, &[-0.5; 480])
            .unwrap()
    );
    until(|| observer.signals().radio_keyed() && observer.signals().pcm_epoch() > accepted).await;
    assert!(pump.active());
    assert_eq!(keys.key(), Some(true));
    drop(pump);
    peer.abort();
}

#[tokio::test]
async fn disconnected_sideband_can_only_confirm_at_a_complete_frame_boundary() {
    use tokio::io::AsyncWriteExt;

    for partial in [false, true] {
        let f = fixture();
        let keys = Arc::new(ReceiveStatus::unkeyed());
        let (mut path, _worker) =
            Path::prepare(f.endpoint, f.station, &f.grant, Some(keys)).unwrap();
        let (mut side, mut peer) = tokio::net::UnixStream::pair().unwrap();
        // Leaving data unread at peer close exercises a real Unix-stream
        // reset where supported, rather than injecting a synthetic error.
        side.write_all(&[0]).await.unwrap();
        if partial {
            let release = HardRelease {
                serial: 1,
                key_floor: 1,
                pcm_floor: 240,
            };
            peer.write_all(&release.encode()[..1]).await.unwrap();
        }
        drop(peer);
        let result = timeout(Duration::from_secs(1), path.run_ordered(Some(side)))
            .await
            .unwrap();
        assert_eq!(result, if partial { Err(()) } else { Ok(true) });
        assert_eq!(path.release_serial, 0);
        assert!(path.finish_token.is_none());
    }
}

#[test]
fn detached_rtc_tail_retires_when_the_station_stops() {
    check_detached_rtc_tail_retirement(TailRetirement::Station);
}

#[test]
fn detached_rtc_tail_retires_after_an_account_policy_change() {
    check_detached_rtc_tail_retirement(TailRetirement::Account);
}

#[test]
fn detached_rtc_tail_retires_when_station_admission_is_inhibited() {
    check_detached_rtc_tail_retirement(TailRetirement::Inhibit);
}

#[test]
fn detached_rtc_tail_survives_current_polls_before_admission_inhibition() {
    check_detached_rtc_tail_retirement(TailRetirement::DelayedInhibit);
}

#[derive(Clone, Copy)]
enum TailRetirement {
    Station,
    Account,
    Inhibit,
    DelayedInhibit,
}

fn check_detached_rtc_tail_retirement(retirement: TailRetirement) {
    use super::super::{
        attachments::tests::with_station, dispatcher::tests::retire_test_parent_with_tail_accounts,
    };
    use rpt_advanced_core::link::PeerInput;
    use std::sync::atomic::Ordering;

    with_station(move |station| async move {
        let mut f = fixture();
        let owner = f.endpoint.ingress.observer();
        let keys = Arc::new(ReceiveStatus::unkeyed());
        let (station_child, worker_child) = tokio::net::UnixStream::pair().unwrap();
        let pump = Pump::start_ordered(
            f.endpoint,
            f.station,
            &f.grant,
            Some(keys.clone()),
            Some(station_child),
        )
        .unwrap();
        let peer = tokio::spawn(run_pcm(f.remote));
        // Prime the real converter at 48 kHz, retaining the final six blocks.
        let mut cadence = tokio::time::interval(Duration::from_millis(10));
        let mut warmed = false;
        for slot in 0..18 {
            cadence.tick().await;
            let previous = owner.signals().pcm_epoch();
            let now = now_ns();
            let expiry = now + 80_000_000;
            assert!(
                f.events
                    .send(
                        now,
                        Event {
                            kind: EventKind::RemoteKey(true),
                            token: slot + 1,
                            expires: expiry,
                        },
                    )
                    .unwrap()
            );
            assert!(
                f.microphone
                    .publish_received(now, slot * 480, expiry, now, &[0.25; 480])
                    .unwrap()
            );
            until(|| owner.signals().pcm_epoch() > previous).await;
            if slot < 12 {
                let mut audio = [0.0; 480];
                warmed |= f.inbound.render(&mut audio).unwrap() != 0
                    && audio.iter().any(|sample| *sample > 0.01);
            }
        }
        assert!(warmed && owner.signals().radio_keyed());
        assert!(owner.observe().unwrap().available_samples >= 480);
        let account_fixture = if matches!(retirement, TailRetirement::Account) {
            use std::io::{Read, Write};
            let path =
                std::env::temp_dir().join(format!("rtc-tail-policy-{}.sock", Uuid::new_v4()));
            let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
            let broker = std::thread::spawn(move || {
                let (mut peer, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                peer.read_to_end(&mut request).unwrap();
                let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
                assert_eq!(request["op"], "policy-edit");
                peer.write_all(br#"{"result":{"updated":true}}"#).unwrap();
            });
            let config = serde_json::from_value(serde_json::json!({
                "account_socket":path, "issuer":"https://fixture.local"
            }))
            .unwrap();
            Some((
                Arc::new(crate::management::access::Access::new(config)),
                path,
                broker,
            ))
        } else {
            None
        };
        let (closed, supervisor) = retire_test_parent_with_tail_accounts(
            &station,
            pump,
            f.grant,
            keys.clone(),
            false,
            false,
            account_fixture
                .as_ref()
                .map(|(accounts, _, _)| accounts.clone()),
        )
        .await;
        until(|| f.inbound.finite_playout().is_some()).await;
        assert_eq!(f.inbound.finite_playout(), Some(true));
        assert!(!closed.load(Ordering::Acquire));
        // Authority belongs to the actual lifecycle owner. A stopped station
        // cannot keep a detached output alive even when its worker stays open.
        if let Some((accounts, path, broker)) = account_fixture {
            let revision = accounts.authority_revision();
            accounts.fixture_policy_edit(serde_json::json!([])).unwrap();
            broker.join().unwrap();
            std::fs::remove_file(path).unwrap();
            assert_eq!(accounts.authority_revision(), revision + 1);
        } else if matches!(
            retirement,
            TailRetirement::Inhibit | TailRetirement::DelayedInhibit
        ) {
            if matches!(retirement, TailRetirement::DelayedInhibit) {
                sleep(Duration::from_millis(35)).await;
                assert!(!closed.load(Ordering::Acquire));
                assert!(owner.signals().radio_keyed());
                assert_eq!(f.inbound.finite_playout(), Some(true));
            }
            station.inhibit_modular();
            assert!(!station.modular_observed().status_ready);
        } else {
            let weak = Arc::downgrade(&station);
            assert_eq!(crate::lifecycle::tests::fixture_stop(), 0);
            drop(station);
            assert!(weak.upgrade().is_none());
        }
        until(|| closed.load(Ordering::Acquire)).await;
        assert!(owner.signals().ended());
        assert_eq!(keys.key(), Some(false));
        // The retired consumer can retain a sealed token until it is read;
        // the authorization fence must prevent any further audible output.
        assert!(!owner.signals().radio_keyed());
        let accepted = owner.signals().pcm_epoch();
        sleep(Duration::from_millis(10)).await;
        let mut output = [0.0; 480];
        f.inbound.render(&mut output).unwrap();
        assert!(output.iter().all(|sample| sample.abs() < 0.01));
        assert_eq!(owner.signals().pcm_epoch(), accepted);
        drop(worker_child);
        peer.abort();
        timeout(Duration::from_secs(1), supervisor)
            .await
            .unwrap()
            .unwrap();
    });
}

#[tokio::test]
async fn native_transport_close_local_pause_prevents_a_new_tail() {
    use rpt_advanced_core::link::PeerInput;
    let mut f = fixture();
    let observer = f.endpoint.ingress.observer();
    let isolation = f.endpoint.isolation.clone();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (station_release, provider_release) = tokio::net::UnixStream::pair().unwrap();
    let pump = Pump::start_ordered(
        f.endpoint,
        f.station,
        &f.grant,
        Some(keys.clone()),
        Some(station_release),
    )
    .unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    let now = now_ns();
    let expires = now + 100_000_000;
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 1,
                    expires,
                }
            )
            .unwrap()
    );
    assert!(
        f.microphone
            .publish_received(now, 0, expires, now, &[0.25; 480])
            .unwrap()
    );
    until(|| observer.signals().radio_keyed() && observer.signals().pcm_epoch() > 0).await;
    let accepted = observer.signals().pcm_epoch();
    let pause = isolation.hold().unwrap();
    // Both changes occur before the single-threaded media task resumes.
    drop(provider_release);
    until(|| observer.signals().ended()).await;
    assert!(now_ns() < f.grant.expires);
    assert!(!pump.transport_draining());
    assert!(!pump.active());
    assert_eq!(keys.key(), Some(false));
    assert_ne!(f.inbound.finite_playout(), Some(true));
    assert_eq!(observer.signals().pcm_epoch(), accepted);
    drop(pause);
    peer.abort();
    eprintln!("ACTUAL_LOCAL_PAUSE_BEFORE_NATIVE_TRANSPORT_CLOSE_PASS");
}

#[tokio::test]
async fn native_transport_close_local_pause_retires_a_draining_tail() {
    use rpt_advanced_core::link::PeerInput;
    let mut f = fixture();
    let observer = f.endpoint.ingress.observer();
    let isolation = f.endpoint.isolation.clone();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (station_release, provider_release) = tokio::net::UnixStream::pair().unwrap();
    let pump = Pump::start_ordered(
        f.endpoint,
        f.station,
        &f.grant,
        Some(keys.clone()),
        Some(station_release),
    )
    .unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    let now = now_ns();
    let expires = now + 100_000_000;
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 1,
                    expires,
                }
            )
            .unwrap()
    );
    assert!(
        f.microphone
            .publish_received(now, 0, expires, now, &[0.25; 480])
            .unwrap()
    );
    until(|| observer.signals().radio_keyed() && observer.signals().pcm_epoch() > 0).await;
    let accepted = observer.signals().pcm_epoch();
    drop(provider_release);
    until(|| pump.transport_draining() && f.inbound.finite_playout() == Some(true)).await;
    assert!(observer.signals().radio_keyed());
    let pause = isolation.hold().unwrap();
    until(|| observer.signals().ended()).await;
    assert!(now_ns() < f.grant.expires);
    assert!(!pump.transport_draining());
    assert!(!pump.active());
    assert_eq!(keys.key(), Some(false));
    let mut out = [0.; 480];
    f.inbound.render(&mut out).unwrap();
    assert!(out.iter().all(|sample| sample.abs() < 0.01));
    assert_eq!(observer.signals().pcm_epoch(), accepted);
    drop(pause);
    peer.abort();
    eprintln!("ACTUAL_LOCAL_PAUSE_DURING_NATIVE_TRANSPORT_DRAIN_PASS");
}

#[tokio::test]
async fn native_gap82_webrtc_rejects_concurrent_end_between_admission_reads() {
    let f = fixture();
    let observer = f.endpoint.ingress.observer();
    let (path, _worker) = Path::prepare(f.endpoint, f.station, &f.grant, None).unwrap();
    assert!(path.locally_admitted());
    let started = Arc::new(std::sync::Barrier::new(2));
    let finished = Arc::new(std::sync::Barrier::new(2));
    let ended = std::thread::spawn({
        let started = started.clone();
        let finished = finished.clone();
        move || {
            started.wait();
            observer.signals().end();
            finished.wait();
        }
    });
    super::LOCAL_ADMISSION_TEST_WAIT.with(|wait| {
        assert!(wait.borrow_mut().replace((started, finished)).is_none());
    });
    assert!(!path.locally_admitted());
    ended.join().unwrap();
    assert!(path.endpoint.ingress.signals().ended());
    eprintln!("ACTUAL_CONCURRENT_WEBRTC_END_REFUSED");
}

#[tokio::test]
async fn native_gap86_ordered_sideband_non_close_io_error_is_not_eof() {
    let f = fixture();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (mut path, _worker) = Path::prepare(f.endpoint, f.station, &f.grant, Some(keys)).unwrap();
    let side = super::super::unconnected_test_stream();
    assert_eq!(
        timeout(Duration::from_secs(1), path.run_ordered(Some(side)))
            .await
            .unwrap(),
        Err(())
    );
    assert!(path.finish_token.is_none());
    eprintln!("ACTUAL_NON_CLOSE_SIDEBAND_IO_ERROR_REFUSED");
}

#[tokio::test]
async fn native_gap86_sideband_ready_after_confirmation_deadline_refuses_tail() {
    use rpt_advanced_core::link::PeerInput;
    let mut f = fixture();
    let observer = f.endpoint.ingress.observer();
    let keys = Arc::new(ReceiveStatus::unkeyed());
    let (station_release, provider_release) = tokio::net::UnixStream::pair().unwrap();
    let pump = Pump::start_ordered(
        f.endpoint,
        f.station,
        &f.grant,
        Some(keys.clone()),
        Some(station_release),
    )
    .unwrap();
    let peer = tokio::spawn(run_pcm(f.remote));
    let now = now_ns();
    let expiry = now + 100_000_000;
    assert!(
        f.microphone
            .publish_received(now, 0, expiry, now, &[0.25; 480])
            .unwrap()
    );
    assert!(
        f.events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 1,
                    expires: expiry
                }
            )
            .unwrap()
    );
    until(|| observer.signals().radio_keyed() && observer.signals().pcm_epoch() > 0).await;
    let accepted = observer.signals().pcm_epoch();
    peer.abort();
    let _ = peer.await;
    until(|| {
        pump.owner
            .confirming
            .load(std::sync::atomic::Ordering::Acquire)
    })
    .await;
    assert!(pump.active() && observer.signals().radio_keyed());
    // Let the actual confirmation deadline expire after the sideband read
    // is ready, before that readiness can authorize a finite tail.
    super::CONFIRM_READ_PAUSE.with(|pause| assert!(!pause.replace(true)));
    drop(provider_release);
    timeout(Duration::from_secs(4), async {
        while !observer.signals().ended() {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert!(!super::CONFIRM_READ_PAUSE.with(|pause| pause.get()));
    assert!(!pump.transport_draining());
    assert_eq!(f.inbound.finite_playout(), None);
    assert_eq!(observer.signals().pcm_epoch(), accepted);
    assert_eq!(keys.key(), Some(false));
    eprintln!("ACTUAL_LATE_CONFIRMATION_READ_REFUSED_FINITE_TAIL");
}

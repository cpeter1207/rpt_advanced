//! Finite native Opus tails and resumed source coordinates on one negotiated track.

use super::*;
use crate::{
    fixture::station::{self, LOCAL},
    host::webrtc::Endpoint,
    lifecycle::tests::{fixture_engine, fixture_stop},
    link::source_clock::SourceClock,
    management::webrtc_session::CandidateKey,
};
use rpt_advanced_core::audio::{AudioSpan, LinkAudioQueue};
use rpt_advanced_core::config::resources::candidate::ResourceKind;
use serde_json::json;
use std::{io::ErrorKind, net::UdpSocket as LoopbackSocket, thread};
use webrtc::{
    Candidate, ChannelConfig, Reliability, Rtc, SdpAnswer, SdpPendingOffer, channel::Control,
    opus::PACKET_FRAMES,
};

const FRAMES: usize = PACKET_FRAMES as usize;

fn browser_audio_offer(direction: webrtc::Direction) -> (Rtc, Mid, SdpOffer, SdpPendingOffer) {
    audio_offer(webrtc::transport(Instant::now()), direction)
}

fn audio_offer(
    mut browser: Rtc,
    direction: webrtc::Direction,
) -> (Rtc, Mid, SdpOffer, SdpPendingOffer) {
    let mut change = browser.sdp_api();
    let mid = change.add_media(MediaKind::Audio, direction, None, None, None);
    change.add_channel_with_config(ChannelConfig {
        label: "control".into(),
        protocol: webrtc::CHANNEL_PROTOCOL.into(),
        ordered: true,
        reliability: Reliability::Reliable,
        negotiated: None,
    });
    let (offer, pending) = change.apply().unwrap();
    (browser, mid, offer, pending)
}

pub(super) async fn connected_audio() -> (UdpDriver, UdpDriver, Mid) {
    connected_audio_with(webrtc::transport(Instant::now())).await
}

pub(super) async fn connected_audio_with(browser: Rtc) -> (UdpDriver, UdpDriver, Mid) {
    let (mut browser, mid, offer, pending) = audio_offer(browser, webrtc::Direction::SendRecv);
    let (station, answer) = webrtc::accept_offer(Instant::now(), offer).unwrap();
    browser.sdp_api().accept_answer(pending, answer).unwrap();
    let socket = || UdpSocket::bind(("127.0.0.1", 0));
    let mut browser = UdpDriver::new(browser, socket().await.unwrap()).unwrap();
    let mut station = UdpDriver::new(station, socket().await.unwrap()).unwrap();
    browser.add_remote_candidate(station.candidate()).unwrap();
    station.add_remote_candidate(browser.candidate()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::select! {
                event = browser.next_event() => { event.unwrap(); }
                event = station.next_event() => {
                    if let Event::ChannelOpen(id, _) = event.unwrap() {
                        assert_eq!(station.bind_channel(id, TIMING_LIFETIME_MS), Some(ChannelKind::Control));
                        break;
                    }
                }
            }
        }
    })
    .await
    .expect("establish the authorized transport's anchor channel");
    (station, browser, mid)
}

fn exchange_candidate(
    sessions: &mut Sessions,
    browser: &mut UdpDriver,
    key: WorkKey,
    candidate: Candidate,
) {
    browser
        .add_remote_candidate(&candidate.to_sdp_string())
        .unwrap();
    sessions
        .candidate(CandidateWork {
            key: CandidateKey {
                offer: key,
                sequence: 0,
            },
            contents: Some(SecretBytes::new(browser.candidate().as_bytes().to_vec())),
        })
        .unwrap();
}

fn pending_answer(sessions: &mut Sessions, key: WorkKey) -> (SdpAnswer, SocketAddr) {
    let (answer, candidate) = pending_answer_candidate(sessions, key);
    (answer, candidate.addr())
}

fn pending_answer_candidate(sessions: &mut Sessions, key: WorkKey) -> (SdpAnswer, Candidate) {
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut receipt = || loop {
        if let Some(receipt) = sessions.next_receipt() {
            break receipt;
        }
        assert!(Instant::now() < deadline, "expected a session receipt");
        thread::sleep(Duration::from_millis(2));
    };
    let Receipt::Answer { key: answer, sdp } = receipt() else {
        panic!("expected the SDP answer before ICE candidates");
    };
    assert_eq!(answer, key);
    let answer = SdpAnswer::from_sdp_string(std::str::from_utf8(sdp.expose_bytes()).unwrap())
        .expect("browser accepts the native SDP syntax");
    let Receipt::LocalCandidate {
        key: candidate,
        sequence: 0,
        contents: Some(contents),
    } = receipt()
    else {
        panic!("expected the first local ICE candidate");
    };
    assert_eq!(candidate, key);
    let candidate =
        Candidate::from_sdp_string(std::str::from_utf8(contents.expose_bytes()).unwrap())
            .expect("native ICE candidate can be parsed");
    assert!(candidate.addr().ip().is_loopback());
    assert!(matches!(
        receipt(),
        Receipt::LocalCandidate { key: end, sequence: 1, contents: None } if end == key
    ));
    (answer, candidate)
}

fn require_socket_released(address: SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match LoopbackSocket::bind(address) {
            Ok(_) => break,
            Err(error) if error.kind() == ErrorKind::AddrInUse && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("closing the session must release its UDP socket: {error}"),
        }
    }
}

fn session_engine() -> Arc<Engine> {
    let configuration = station::prepare(
        &[(LOCAL, "1000", json!({}))],
        &[(
            LOCAL,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    unsafe {
        fixture_engine(
            configuration,
            crate::fixture::host_descriptor(),
            crate::fixture::control_descriptor(),
        )
    }
    .unwrap()
}

struct StopFixture;
impl Drop for StopFixture {
    fn drop(&mut self) {
        let status = fixture_stop();
        if !thread::panicking() {
            assert_eq!(status, 0);
        }
    }
}

#[test]
fn native_session_fences_old_ice_and_releases_the_same_socket() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let engine = session_engine();
    let _stop = StopFixture;
    let active = engine.modular_observed();
    let revision = active.active_revision.as_deref().unwrap();
    let key = WorkKey {
        session: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
        port: LOCAL.parse().unwrap(),
        ice_generation: 1,
    };
    let binding = "00000000-0000-4000-8000-000000000003".parse().unwrap();
    let epochs = Arc::new(AtomicU64::new(0));
    let work = |key, offer: &SdpOffer| OfferWork {
        key,
        binding,
        epochs: Arc::clone(&epochs),
        direction: Direction::ReceiveOnly,
        sdp: SecretBytes::new(offer.to_sdp_string().into_bytes()),
    };
    let owner = active.owners[&key.port];
    let until = Instant::now() + Duration::from_secs(30);
    let mut sessions = Sessions::new(Arc::downgrade(&engine), "127.0.0.1".parse().unwrap(), None)
        .expect("packaged native WebRTC providers");
    let [principal, _] = super::super::tests::principals();
    let now = Instant::now();
    let approve = |sessions: &mut Sessions, direction, revision, generation| {
        sessions.approve(&principal, key.port, direction, revision, generation, now)
    };
    assert!(matches!(
        approve(&mut sessions, Direction::ReceiveOnly, "inactive", owner),
        Err(Fault::Unavailable)
    ));
    assert!(matches!(
        approve(&mut sessions, Direction::ReceiveOnly, revision, owner ^ 1),
        Err(Fault::Unavailable)
    ));
    let jitter = sessions.jitter.take();
    assert!(matches!(
        approve(&mut sessions, Direction::Transceive, revision, owner),
        Err(Fault::Unavailable)
    ));
    let permitted = approve(&mut sessions, Direction::ReceiveOnly, revision, owner).unwrap();
    assert_eq!(permitted.direction, Direction::ReceiveOnly);
    assert_eq!(permitted.until, now + AUTHORIZATION_LIFETIME);
    sessions.jitter = jitter;

    let (mut browser, _, offer, pending) = browser_audio_offer(webrtc::Direction::RecvOnly);
    assert_eq!(
        sessions.offer(work(key, &offer), "inactive", owner, until),
        Err(Fault::Unavailable)
    );
    sessions
        .offer(work(key, &offer), revision, owner, until)
        .unwrap();
    assert_eq!(
        sessions.offer(work(key, &offer), revision, owner, until),
        Err(Fault::Conflict)
    );
    let (answer, address) = pending_answer(&mut sessions, key);
    browser.sdp_api().accept_answer(pending, answer).unwrap();
    assert_eq!(
        LoopbackSocket::bind(address).unwrap_err().kind(),
        ErrorKind::AddrInUse
    );

    let mut restart = browser.sdp_api();
    restart.ice_restart(true);
    let (offer, pending) = restart.apply().unwrap();
    let next = WorkKey {
        ice_generation: 2,
        ..key
    };
    sessions.restart(key, work(next, &offer), until).unwrap();
    sessions.close(key);
    assert_eq!(sessions.renew(key, until), Err(Fault::Gone));
    assert_eq!(
        sessions.candidate(CandidateWork {
            key: CandidateKey {
                offer: key,
                sequence: 0
            },
            contents: None,
        }),
        Err(Fault::Gone)
    );
    let (answer, restarted_address) = pending_answer(&mut sessions, next);
    browser.sdp_api().accept_answer(pending, answer).unwrap();
    assert_eq!(restarted_address, address);
    sessions.renew(next, until).unwrap();

    sessions.close(next);
    assert_eq!(sessions.renew(next, until), Err(Fault::Gone));
    assert!(sessions.next_receipt().is_none());
    require_socket_released(address);

    // An offer can expire while its serial worker is waiting to run. A
    // terminal receipt must clear transport ownership even before ICE connects.
    let (_, _, offer, _) = browser_audio_offer(webrtc::Direction::RecvOnly);
    sessions
        .offer(work(key, &offer), revision, owner, Instant::now())
        .unwrap();
    let (_, expired_address) = pending_answer(&mut sessions, key);
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if let Some(receipt) = sessions.next_receipt() {
            assert!(matches!(receipt, Receipt::Closed(closed) if closed == key));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expired native offer did not retire"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(sessions.renew(key, until), Err(Fault::Gone));
    assert!(sessions.next_receipt().is_none());
    require_socket_released(expired_address);
}

#[test]
fn transceive_restart_preserves_control_and_rejects_an_incompatible_timing_channel() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let engine = session_engine();
    let _stop = StopFixture;
    let active = engine.modular_observed();
    let revision = active.active_revision.as_deref().unwrap();
    let key = WorkKey {
        session: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
        port: LOCAL.parse().unwrap(),
        ice_generation: 1,
    };
    let mut sessions =
        Sessions::new(Arc::downgrade(&engine), "127.0.0.1".parse().unwrap(), None).unwrap();
    let owner = active.owners[&key.port];
    let [principal, _] = super::super::tests::principals();
    let until = sessions
        .approve(
            &principal,
            key.port,
            Direction::Transceive,
            revision,
            owner,
            Instant::now(),
        )
        .unwrap()
        .until;
    let epochs = Arc::new(AtomicU64::new(0));
    let work = |key, offer: &SdpOffer| OfferWork {
        key,
        binding: "00000000-0000-4000-8000-000000000003".parse().unwrap(),
        epochs: Arc::clone(&epochs),
        direction: Direction::Transceive,
        sdp: SecretBytes::new(offer.to_sdp_string().into_bytes()),
    };
    let mut rtc = webrtc::transport(Instant::now());
    let mut change = rtc.sdp_api();
    change.add_media(
        MediaKind::Audio,
        webrtc::Direction::SendRecv,
        None,
        None,
        None,
    );
    // A browser that uses the default reliable/ordered options for timing
    // still has a valid control channel, but no negotiated timing channel.
    for label in ["control", "timing"] {
        change.add_channel_with_config(ChannelConfig {
            label: label.into(),
            protocol: webrtc::CHANNEL_PROTOCOL.into(),
            ordered: true,
            reliability: Reliability::Reliable,
            negotiated: None,
        });
    }
    let (offer, pending) = change.apply().unwrap();
    sessions
        .offer(work(key, &offer), revision, owner, until)
        .unwrap();
    let (answer, candidate) = pending_answer_candidate(&mut sessions, key);
    let address = candidate.addr();
    rtc.sdp_api().accept_answer(pending, answer).unwrap();

    let executor = runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    executor.block_on(async {
        let mut browser = UdpDriver::new(rtc, UdpSocket::bind(("127.0.0.1", 0)).await.unwrap()).unwrap();
        exchange_candidate(&mut sessions, &mut browser, key, candidate);
        let wait = Duration::from_secs(5);
        let control = tokio::time::timeout(wait, async {
            let mut control = None;
            let mut closed = None;
            loop {
                match browser.next_event().await.unwrap() {
                    Event::ChannelOpen(id, label) if label == "control" => {
                        assert_eq!(browser.bind_channel(id, TIMING_LIFETIME_MS), Some(ChannelKind::Control));
                        control = Some(id);
                    }
                    Event::ChannelClose(id) => closed = Some(id),
                    Event::ChannelData(_) | Event::Closed => panic!("incomplete setup must stay private"),
                    _ => {}
                }
                if let (Some(control), Some(unsupported)) = (control, closed) {
                    assert_ne!(control, unsupported);
                    break control;
                }
            }
        }).await.expect("peer rejects the unsuitable channel while control stays open");
        assert!(matches!(sessions.next_receipt(), Some(Receipt::CandidateAccepted(candidate)) if candidate.offer == key));
        assert!(browser.connection_state().secure_connected());
        let (offer, pending) = browser.restart_offer().unwrap();
        let next = WorkKey { ice_generation: 2, ..key };
        sessions.restart(key, work(next, &offer), until).unwrap();
        let (answer, candidate) = pending_answer_candidate(&mut sessions, next);
        assert_eq!(candidate.addr(), address);
        browser.accept_restart_answer(pending, answer).unwrap();
        exchange_candidate(&mut sessions, &mut browser, next, candidate);
        tokio::time::timeout(wait, async {
            while !browser.connection_state().secure_connected() {
                match browser.next_event().await.unwrap() {
                    Event::ChannelData(_) | Event::ChannelClose(_) | Event::Closed => panic!("restart must preserve the unready control channel"),
                    _ => {}
                }
            }
        }).await.expect("secure transport must recover on the same socket");
        assert_eq!(browser.bound_channel_kind(control), Some(ChannelKind::Control));
        let request = br#"{"type":"request_talk","ice_generation":"2"}"#;
        assert!(browser.write_channel(ChannelKind::Control, false, request, 4096, 4096).unwrap());
        // Pump the real SCTP association while the timing channel is absent.
        // Any ready or talk-grant response here would expose an unadmitted route.
        let observation = tokio::time::sleep(Duration::from_millis(200));
        tokio::pin!(observation);
        loop {
            tokio::select! {
                _ = &mut observation => break,
                event = browser.next_event() => match event.unwrap() {
                    Event::ChannelData(_) | Event::Closed | Event::ChannelClose(_) => {
                        panic!("unready request must leave control open without a grant");
                    }
                    _ => {}
                }
            }
        }
        browser.close_channel(control);
        tokio::time::timeout(wait, async {
            loop {
                match sessions.next_receipt() {
                    Some(Receipt::CandidateAccepted(candidate)) => assert_eq!(candidate.offer, next),
                    Some(Receipt::Closed(closed)) => { assert_eq!(closed, next); break; }
                    Some(_) => panic!("incomplete channels must never attach a station route"),
                    None => {}
                }
                tokio::select! {
                    event = browser.next_event() => {
                        assert!(!matches!(event.unwrap(), Event::ChannelData(_)));
                    }
                    _ = tokio::time::sleep(Duration::from_millis(2)) => {}
                }
            }
        }).await.expect("closing the bound control channel must retire its session");
    });
    assert_eq!(sessions.renew(key, until), Err(Fault::Gone));
    assert_eq!(
        sessions.renew(
            WorkKey {
                ice_generation: 2,
                ..key
            },
            until
        ),
        Err(Fault::Gone)
    );
    require_socket_released(address);
}

#[test]
fn restart_during_station_admission_attaches_only_the_new_generation() {
    use std::sync::mpsc::sync_channel;
    use webrtc::channel::Coordinate;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let engine = session_engine();
    let _stop = StopFixture;
    let active = engine.modular_observed();
    let revision = active.active_revision.as_deref().unwrap();
    let key = WorkKey {
        session: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
        port: LOCAL.parse().unwrap(),
        ice_generation: 1,
    };
    let owner = active.owners[&key.port];
    let binding: Id = "00000000-0000-4000-8000-000000000003".parse().unwrap();
    let epochs = Arc::new(AtomicU64::new(0));
    let work = |key, offer: &SdpOffer| OfferWork {
        key,
        binding,
        epochs: Arc::clone(&epochs),
        direction: Direction::ReceiveOnly,
        sdp: SecretBytes::new(offer.to_sdp_string().into_bytes()),
    };
    let mut sessions =
        Sessions::new(Arc::downgrade(&engine), "127.0.0.1".parse().unwrap(), None).unwrap();
    let [principal, _] = super::super::tests::principals();
    let until = sessions
        .approve(
            &principal,
            key.port,
            Direction::ReceiveOnly,
            revision,
            owner,
            Instant::now(),
        )
        .unwrap()
        .until;
    let mut rtc = webrtc::transport(Instant::now());
    let mut change = rtc.sdp_api();
    change.add_media(
        MediaKind::Audio,
        webrtc::Direction::RecvOnly,
        None,
        None,
        None,
    );
    for (label, ordered, reliability) in [
        ("control", true, Reliability::Reliable),
        (
            "timing",
            false,
            Reliability::MaxPacketLifetime {
                lifetime: TIMING_LIFETIME_MS,
            },
        ),
    ] {
        change.add_channel_with_config(ChannelConfig {
            label: label.into(),
            protocol: webrtc::CHANNEL_PROTOCOL.into(),
            ordered,
            reliability,
            negotiated: None,
        });
    }
    let (offer, pending) = change.apply().unwrap();
    sessions
        .offer(work(key, &offer), revision, owner, until)
        .unwrap();
    let (answer, candidate) = pending_answer_candidate(&mut sessions, key);
    let address = candidate.addr();
    rtc.sdp_api().accept_answer(pending, answer).unwrap();
    let progress = Arc::clone(&sessions.running[&key.session].progress);

    // Keep the serialized host busy while the transport attempts real station admission.
    let (entered, held) = sync_channel(1);
    let (resume, release) = sync_channel(1);
    let blocked_engine = Arc::clone(&engine);
    let blocked = thread::spawn(move || {
        blocked_engine.run(move |_| {
            entered.send(()).unwrap();
            release
                .recv_timeout(Duration::from_secs(15))
                .map_err(|_| rpt_advanced_core::runtime::RuntimeError::Rejected)
        })
    });
    held.recv_timeout(Duration::from_secs(5)).unwrap();

    let executor = runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    executor.block_on(async {
        let mut browser =
            UdpDriver::new(rtc, UdpSocket::bind(("127.0.0.1", 0)).await.unwrap()).unwrap();
        exchange_candidate(&mut sessions, &mut browser, key, candidate);
        let wait = Duration::from_secs(5);
        tokio::time::timeout(wait, async {
            while progress.load(Ordering::Acquire) != 4 {
                tokio::select! {
                    event = browser.next_event() => match event.unwrap() {
                        Event::ChannelOpen(id, _) => assert!(browser.bind_channel(id, TIMING_LIFETIME_MS).is_some()),
                        Event::ChannelData(_) | Event::Closed => panic!("station admission is still pending"),
                        _ => {}
                    },
                    _ = tokio::time::sleep(Duration::from_millis(2)) => {}
                }
            }
        }).await.expect("loopback peer must reach the serialized station admission");
        assert!(matches!(sessions.next_receipt(), Some(Receipt::CandidateAccepted(candidate)) if candidate.offer == key));
        assert!(sessions.next_receipt().is_none());

        sessions.candidate(CandidateWork {
            key: CandidateKey { offer: key, sequence: 1 },
            contents: None,
        }).unwrap();
        let next = WorkKey { ice_generation: 2, ..key };
        let (offer, pending) = browser.restart_offer().unwrap();
        sessions.restart(key, work(next, &offer), until).unwrap();
        resume.send(()).unwrap();
        blocked.join().unwrap().unwrap();

        let (answer, candidate) = pending_answer_candidate(&mut sessions, next);
        assert_eq!(candidate.addr(), address);
        browser.accept_restart_answer(pending, answer).unwrap();
        exchange_candidate(&mut sessions, &mut browser, next, candidate);
        let mut attached = false;
        let mut ready = false;
        tokio::time::timeout(wait, async {
            while !attached || !ready {
                match sessions.next_receipt() {
                    Some(Receipt::CandidateAccepted(candidate)) => assert_eq!(candidate.offer, next),
                    Some(Receipt::Attached(actual)) => {
                        assert_eq!(actual, next);
                        attached = true;
                    }
                    Some(_) => panic!("unexpected receipt after the admitted restart"),
                    None => {}
                }
                tokio::select! {
                    event = browser.next_event() => match event.unwrap() {
                        Event::ChannelOpen(id, _) => assert!(browser.bind_channel(id, TIMING_LIFETIME_MS).is_some()),
                        Event::ChannelData(data) => {
                            assert_eq!(browser.bound_channel_kind(data.id), Some(ChannelKind::Control));
                            assert_eq!(Control::decode(&data.data), Some(Control::Ready {
                                binding: binding.to_string(),
                                ice_generation: Coordinate(2),
                            }));
                            ready = true;
                        }
                        Event::ChannelClose(_) | Event::Closed => panic!("restart must retain both channels"),
                        _ => {}
                    },
                    _ = tokio::time::sleep(Duration::from_millis(2)) => {}
                }
            }
        }).await.expect("only the restarted generation may attach and publish Ready");
        assert!(browser.connection_state().secure_connected());
        sessions.close(next);
    });
    assert_eq!(sessions.renew(key, until), Err(Fault::Gone));
    require_socket_released(address);
}

pub(super) fn test_provider() -> OpusProvider {
    match std::env::var_os("RPTADV_TEST_WEBRTC_OPUS") {
        Some(path) => OpusProvider::load_from(Path::new(&path)),
        None => OpusProvider::load(),
    }
    .unwrap()
}

fn test_playout(provider: &OpusProvider) -> (playout::Playout, Arc<Mutex<WebRtcObservation>>) {
    let key = WorkKey {
        session: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
        port: "00000000-0000-4000-8000-000000000002".parse().unwrap(),
        ice_generation: 1,
    };
    let binding = "00000000-0000-4000-8000-000000000003".parse().unwrap();
    let observation = Arc::new(Mutex::new(WebRtcObservation {
        binding,
        connection_generation: key.ice_generation,
        transceive: false,
        graph_generation: 4,
        anchor: None,
        codec_input: None,
        decoded: None,
        ingress: None,
        sender_rate: None,
        receiver_quality: Vec::new(),
    }));
    let playout =
        playout::Playout::new(provider, key, binding, Arc::default(), observation.clone()).unwrap();
    (playout, observation)
}

async fn check_resume(partial: usize, expected_packets: usize) {
    let (mut station, mut browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let provider = test_provider();
    let decoder = provider.decoder(provider.encoder_bytes()).unwrap();
    let (mut playout, observation) = test_playout(&provider);
    let clock = Arc::new(SourceClock::new(Instant::now() - Duration::from_secs(1)));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(3 * FRAMES, 4).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock.clone(), egress);
    // The first source turn is old enough to drain when its queue empties, but still fresh.
    let span = AudioSpan {
        generation: 4,
        burst: 5,
        source_start: 96_000,
        stream: clock.stream(),
        born_ns: Some(clock.now_ns() - 90_000_000),
    };
    let count = FRAMES + partial;
    let pcm: Vec<_> = (0..count).map(|i| (i as f32 * 0.13).sin() * 0.2).collect();
    assert_eq!(source.write(span, &pcm), 0);
    playout
        .send(&mut endpoint, &mut station, track)
        .expect("first full packet");
    let first = observation
        .lock()
        .unwrap()
        .anchor
        .clone()
        .expect("initial anchor");
    // Exactly one empty-queue turn before fresh PCM arrives. With 800 extra samples
    // the finite flush spans two 960-tick packets because of the Opus lookahead.
    playout
        .send(&mut endpoint, &mut station, track)
        .expect("idle drain");
    let resumed = AudioSpan {
        source_start: span.source_start + count as u64,
        born_ns: Some(clock.now_ns()),
        ..span
    };
    assert_eq!(source.write(resumed, &pcm[..FRAMES]), 0);
    for _ in 0..3 {
        playout
            .send(&mut endpoint, &mut station, track)
            .expect("resume after one idle turn");
        if observation
            .lock()
            .unwrap()
            .anchor
            .as_ref()
            .is_some_and(|a| a.source_sample.0 == resumed.source_start)
        {
            break;
        }
    }
    let current = observation
        .lock()
        .unwrap()
        .anchor
        .clone()
        .expect("resumed anchor");
    assert_eq!(current.source_sample.0, resumed.source_start);
    assert_eq!(current.time_ns.map(|t| t.0), resumed.born_ns);
    assert!(current.epoch.0 > first.epoch.0);
    assert_eq!(current.source_generation, first.source_generation);
    assert_eq!(current.binding, first.binding);
    assert_eq!(current.ssrc, first.ssrc);

    let mut packets = Vec::new();
    let mut anchors = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while packets.len() < expected_packets || anchors.len() < 2 {
            tokio::select! {
                event = station.next_event() => { event.unwrap(); }
                event = browser.next_event() => match event.unwrap() {
                    Event::RtpPacket(packet) => {
                        assert_eq!(*packet.header.ssrc, current.ssrc);
                        assert_eq!(packet.header.payload_type, track.1);
                        assert_eq!(decoder.inspect(&packet.payload).unwrap().frames, PACKET_FRAMES);
                        packets.push((*packet.seq_no, packet.time.numer()));
                    }
                    Event::ChannelData(data) => {
                        let Some(Control::Anchor { reference }) = Control::decode(&data.data) else {
                            panic!("expected the Product anchor on the control channel");
                        };
                        anchors.push(reference);
                    }
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("all finite Opus packets and both anchors reached the receiving peer");
    assert_eq!(anchors, [first.clone(), current.clone()]);
    assert_eq!(packets.len(), expected_packets);
    for pair in packets.windows(2) {
        assert_eq!(
            pair[1],
            (pair[0].0 + 1, pair[0].1 + u64::from(PACKET_FRAMES))
        );
    }
    assert_eq!(first.source_sample.0, span.source_start);
    let lookahead = first.rtp_timestamp.0 - packets[0].1;
    assert!(lookahead > 0 && lookahead < u64::from(PACKET_FRAMES));
    assert_eq!(
        current.rtp_timestamp.0,
        packets.last().unwrap().1 + lookahead
    );
}

#[tokio::test]
async fn idle_full_opus_tail_resumes_at_a_new_wire_anchor() {
    check_resume(0, 3).await;
}

#[tokio::test]
async fn idle_partial_opus_tail_resumes_at_a_new_wire_anchor() {
    check_resume(800, 4).await;
}

#[tokio::test]
async fn expired_opus_tail_is_skipped_before_a_short_burst_and_fresh_anchor() {
    let (mut station, mut browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let provider = test_provider();
    let mut decoder = provider.decoder(provider.encoder_bytes()).unwrap();
    let (mut playout, observation) = test_playout(&provider);
    let clock = Arc::new(SourceClock::new(Instant::now() - Duration::from_secs(1)));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(FRAMES, 2).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock.clone(), egress);
    let mut send = || playout.send(&mut endpoint, &mut station, track).unwrap();
    let first = AudioSpan {
        generation: 4,
        burst: 1,
        source_start: 96_000,
        stream: clock.stream(),
        born_ns: Some(clock.now_ns()),
    };
    assert_eq!(source.write(first, &[0.0; FRAMES]), 0);
    send();
    let anchor = || observation.lock().unwrap().anchor.clone();
    let initial = anchor().unwrap();

    // The next service turn is past the 200 ms freshness bound of the packet end.
    tokio::time::sleep(Duration::from_millis(250)).await;
    send();
    assert!(anchor().is_none());

    // Just half a frame of current audio, old enough for a regular idle flush.
    let short = AudioSpan {
        burst: 2,
        source_start: first.source_start + 8_160,
        born_ns: Some(clock.now_ns() - 80_000_000),
        ..first
    };
    let tone: Vec<_> = (0..FRAMES / 2)
        .map(|i| (i as f32 * 0.16).sin() * 0.3)
        .collect();
    assert_eq!(source.write(short, &tone), 0);
    send();
    if let Some(reported) = anchor() {
        assert!(reported.epoch.0 > initial.epoch.0);
        assert_eq!(reported.source_sample.0, short.source_start);
    }

    let resumed = AudioSpan {
        burst: 3,
        source_start: short.source_start + 4 * FRAMES as u64,
        born_ns: Some(clock.now_ns()),
        ..short
    };
    assert_eq!(source.write(resumed, &[0.0; FRAMES]), 0);
    send();
    let current = anchor().unwrap();
    assert!(current.epoch.0 > initial.epoch.0);
    assert_eq!(current.source_sample.0, resumed.source_start);

    let mut packets = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while packets.len() < 3 {
            tokio::select! {
                event = station.next_event() => { event.unwrap(); }
                event = browser.next_event() => if let Event::RtpPacket(packet) = event.unwrap() {
                    assert_eq!(*packet.header.ssrc, current.ssrc);
                    let mut pcm = [0.0; FRAMES];
                    let mut spans = [webrtc::opus::DecodeSpan::default(); 48];
                    let decoded = decoder.decode(&packet.payload, &mut pcm, &mut spans).unwrap();
                    assert_eq!(decoded.frames, FRAMES);
                    if packets.len() == 1 {
                        assert!(pcm.iter().any(|v| v.abs() > 0.01), "short burst was silent");
                    }
                    packets.push((*packet.seq_no, packet.time.numer()));
                }
            }
        }
    })
    .await
    .expect("the receiver got the three fresh packets");

    let (sequence, start) = packets[0];
    assert_eq!(
        packets[1],
        (
            sequence + 1,
            start + short.source_start - first.source_start
        )
    );
    assert_eq!(
        packets[2],
        (
            sequence + 2,
            start + resumed.source_start - first.source_start
        )
    );
    assert_eq!(
        current.rtp_timestamp.0 - packets[2].1,
        initial.rtp_timestamp.0 - start
    );
}

#[tokio::test]
async fn a_source_gap_discards_a_partial_frame_and_starts_a_new_wire_anchor() {
    let (mut station, mut browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let provider = test_provider();
    let (mut playout, observation) = test_playout(&provider);
    let clock = Arc::new(SourceClock::new(Instant::now() - Duration::from_secs(1)));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(3 * FRAMES, 4).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock.clone(), egress);
    let span = AudioSpan {
        generation: 4,
        burst: 7,
        source_start: 96_000,
        stream: clock.stream(),
        born_ns: Some(clock.now_ns()),
    };
    assert_eq!(source.write(span, &[0.1; FRAMES]), 0);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    let first = observation.lock().unwrap().anchor.clone().unwrap();
    assert_eq!(first.source_sample.0, span.source_start);

    let partial = AudioSpan {
        source_start: span.source_start + FRAMES as u64,
        born_ns: Some(clock.now_ns()),
        ..span
    };
    assert_eq!(source.write(partial, &[0.8; FRAMES / 2]), 0);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    assert_eq!(observation.lock().unwrap().anchor.as_ref(), Some(&first));

    let resumed = AudioSpan {
        source_start: partial.source_start + (FRAMES / 2) as u64 + 32,
        born_ns: Some(clock.now_ns()),
        ..span
    };
    assert_eq!(source.write(resumed, &[0.2; FRAMES]), 0);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    let second = observation.lock().unwrap().anchor.clone().unwrap();
    assert_eq!(second.source_sample.0, resumed.source_start);
    assert_eq!(second.time_ns.map(|time| time.0), resumed.born_ns);
    assert_eq!(second.ssrc, first.ssrc);
    assert!(second.epoch.0 > first.epoch.0);

    let mut anchors = Vec::new();
    let mut packets = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while anchors.len() < 2 || packets.len() < 2 {
            tokio::select! {
                event = station.next_event() => { event.unwrap(); }
                event = browser.next_event() => match event.unwrap() {
                    Event::RtpPacket(packet) => {
                        assert_eq!(*packet.header.ssrc, second.ssrc);
                        packets.push((*packet.seq_no, packet.time.numer()));
                    }
                    Event::ChannelData(data) => {
                        let Some(Control::Anchor { reference }) = Control::decode(&data.data) else {
                            panic!("expected an Opus playout anchor");
                        };
                        anchors.push(reference);
                    }
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("both Opus packets and their anchors reached the browser");
    assert_eq!(anchors, [first, second]);
    assert_eq!(packets[1].0, packets[0].0 + 1);
    assert!(packets[1].1 >= packets[0].1 + u64::from(PACKET_FRAMES));
}

#[tokio::test]
async fn playout_drops_expired_and_retired_source_spans_before_resuming() {
    let (mut station, mut browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let provider = test_provider();
    let (mut playout, observation) = test_playout(&provider);
    let clock = Arc::new(SourceClock::new(Instant::now() - Duration::from_secs(1)));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(2 * FRAMES, 2).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock.clone(), egress);
    let now = clock.now_ns();
    let expired = AudioSpan {
        generation: 4,
        burst: 1,
        source_start: 96_000,
        stream: clock.stream(),
        born_ns: Some(now - 300_000_000),
    };
    let first = AudioSpan {
        source_start: expired.source_start + 14_400,
        born_ns: Some(now),
        ..expired
    };
    assert_eq!(source.write(expired, &[0.8; FRAMES]), 0);
    assert_eq!(source.write(first, &[0.1; FRAMES]), 0);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    let first_anchor = observation.lock().unwrap().anchor.clone().unwrap();
    assert_eq!(first_anchor.source_sample.0, first.source_start);

    // The native callback queued this span before a physical reopen.
    let retired = AudioSpan {
        source_start: first.source_start + FRAMES as u64,
        born_ns: Some(clock.now_ns()),
        ..first
    };
    assert_eq!(source.write(retired, &[0.8; FRAMES]), 0);
    clock.restart();
    playout.send(&mut endpoint, &mut station, track).unwrap();
    assert!(observation.lock().unwrap().anchor.is_none());
    assert!(endpoint.egress.peek_span().is_none());

    let fresh = AudioSpan {
        source_start: retired.source_start + FRAMES as u64,
        stream: clock.stream(),
        born_ns: Some(clock.now_ns()),
        ..retired
    };
    assert_eq!(source.write(fresh, &[0.2; FRAMES]), 0);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    let fresh_anchor = observation.lock().unwrap().anchor.clone().unwrap();
    assert_eq!(fresh_anchor.source_sample.0, fresh.source_start);
    assert_eq!(fresh_anchor.source_generation.0, fresh.stream);
    assert_eq!(fresh_anchor.ssrc, first_anchor.ssrc);
    assert!(fresh_anchor.epoch.0 > first_anchor.epoch.0);

    let mut packets = Vec::new();
    let mut anchors = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while packets.len() < 2 || anchors.len() < 2 {
            tokio::select! {
                event = station.next_event() => { event.unwrap(); }
                event = browser.next_event() => match event.unwrap() {
                    Event::RtpPacket(packet) => {
                        assert_eq!(*packet.header.ssrc, fresh_anchor.ssrc);
                        packets.push((*packet.seq_no, packet.time.numer()));
                    }
                    Event::ChannelData(data) => {
                        let Some(Control::Anchor { reference }) = Control::decode(&data.data) else {
                            panic!("expected a station playout anchor");
                        };
                        anchors.push(reference);
                    }
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("both fresh packets and their anchors reached the receiving peer");
    assert_eq!(anchors, [first_anchor, fresh_anchor]);
    assert_eq!(packets.len(), 2);
    assert_eq!(packets[1].0, packets[0].0 + 1);
    assert_eq!(
        packets[1].1 - packets[0].1,
        fresh.source_start - first.source_start
    );
}

#[tokio::test]
async fn retired_playout_endpoint_discards_retained_and_queued_audio() {
    let (mut station, mut browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let provider = test_provider();
    let (mut playout, observation) = test_playout(&provider);
    let clock = Arc::new(SourceClock::new(Instant::now() - Duration::from_secs(1)));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(2 * FRAMES, 2).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock.clone(), egress);
    let first = AudioSpan {
        generation: 4,
        burst: 5,
        source_start: 96_000,
        stream: clock.stream(),
        born_ns: Some(clock.now_ns() - 90_000_000),
    };
    let pcm = [0.2; FRAMES];
    assert_eq!(source.write(first, &pcm), 0);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    let expected = observation.lock().unwrap().anchor.clone().unwrap();

    // Retire while the encoder still has trailing samples from that endpoint.
    endpoint.ingress.signals().end();
    assert!(!endpoint.admitted());
    playout.send(&mut endpoint, &mut station, track).unwrap();
    let queued = AudioSpan {
        source_start: first.source_start + FRAMES as u64,
        born_ns: Some(clock.now_ns()),
        ..first
    };
    assert_eq!(source.write(queued, &pcm), 0);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    assert!(endpoint.egress.peek_span().is_none());
    assert!(observation.lock().unwrap().anchor.is_none());

    let mut packets = 0;
    let mut anchors = 0;
    tokio::time::timeout(Duration::from_secs(5), async {
        while packets == 0 || anchors == 0 {
            tokio::select! {
                event = station.next_event() => { event.unwrap(); }
                event = browser.next_event() => match event.unwrap() {
                    Event::RtpPacket(packet) => {
                        assert_eq!(*packet.header.ssrc, expected.ssrc);
                        packets += 1;
                    }
                    Event::ChannelData(data) => {
                        assert_eq!(
                            Control::decode(&data.data),
                            Some(Control::Anchor { reference: expected.clone() })
                        );
                        anchors += 1;
                    }
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("the browser received the packet and anchor sent while admitted");
    assert_eq!((packets, anchors), (1, 1));

    let after_retirement = tokio::time::timeout(Duration::from_millis(60), async {
        loop {
            tokio::select! {
                event = station.next_event() => { event.unwrap(); }
                event = browser.next_event() => {
                    if matches!(event.unwrap(), Event::RtpPacket(_) | Event::ChannelData(_)) {
                        break;
                    }
                }
            }
        }
    })
    .await;
    assert!(after_retirement.is_err());
}

#[tokio::test]
async fn hot_station_mix_keeps_both_tones_below_clip_and_a_fresh_solo_run_at_unity() {
    const PACKETS: usize = 22; // Warm the 400 ms meter window and cover the final codec lookahead.
    const VOICE: f64 = 0.9375;
    const TELEMETRY: f64 = 0.5;
    let (mut station, mut browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let provider = test_provider();
    let mut decoder = provider.decoder(provider.encoder_bytes()).unwrap();
    let (mut playout, observation) = test_playout(&provider);
    let clock = Arc::new(SourceClock::default());
    let (mut source, egress) = LinkAudioQueue::new(FRAMES, 2).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock.clone(), egress);
    let mut previous_wire = None;
    let mut previous_anchor = None;
    let mut next_source = 96_000;
    let mut pcm = [0.0; FRAMES];
    let mut decoded = [0.0; FRAMES];
    let mut spans = [webrtc::opus::DecodeSpan::default(); 48];

    for hot in [true, false] {
        // A physical reopen retains the native sample position and creates a fresh media epoch.
        clock.restart();
        let run_start = next_source;
        let telemetry = if hot { TELEMETRY } else { 0.0 };
        for (index, value) in pcm.iter_mut().enumerate() {
            let phase = std::f64::consts::TAU * index as f64 / 48_000.0;
            *value = (VOICE * (1000.0 * phase).cos() + telemetry * (1500.0 * phase).cos()) as f32;
        }
        let mut saw_solo_rms = false;
        for index in 0..PACKETS {
            let span = AudioSpan {
                generation: 4,
                burst: 1,
                stream: clock.stream(),
                source_start: next_source,
                born_ns: Some(clock.now_ns()),
            };
            assert_eq!(source.write(span, &pcm), 0);
            playout.send(&mut endpoint, &mut station, track).unwrap();
            let packet = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    tokio::select! {
                        event = station.next_event() => { event.unwrap(); }
                        event = browser.next_event() => {
                            if let Event::RtpPacket(packet) = event.unwrap() { break packet; }
                        }
                    }
                }
            })
            .await
            .expect("the receiving peer got this Opus packet");
            assert_eq!(packet.header.payload_type, track.1);
            assert_eq!(
                decoder
                    .decode(&packet.payload, &mut decoded, &mut spans)
                    .unwrap()
                    .frames,
                FRAMES
            );
            let wire = (*packet.seq_no, packet.time.numer());
            if let Some((sequence, timestamp)) = previous_wire {
                assert_eq!(wire, (sequence + 1, timestamp + u64::from(PACKET_FRAMES)));
            }
            previous_wire = Some(wire);
            let status = observation.lock().unwrap();
            if index == 0 {
                let anchor = status.anchor.as_ref().unwrap();
                assert_eq!(anchor.ssrc, *packet.header.ssrc);
                assert_eq!(anchor.source_generation.0, clock.stream());
                assert_eq!(anchor.source_sample.0, run_start);
                let lead = anchor.rtp_timestamp.0 - wire.1;
                assert!((1..u64::from(PACKET_FRAMES)).contains(&lead));
                if let Some((previous_epoch, previous_lead)) = previous_anchor {
                    assert!(anchor.epoch.0 > previous_epoch);
                    assert_eq!(lead, previous_lead);
                }
                previous_anchor = Some((anchor.epoch.0, lead));
            }
            if !hot
                && let Some(reading) = status.codec_input
                && let Some(rms) = reading.rms_dbfs
            {
                let expected = 20.0 * (VOICE / 2.0_f64.sqrt()).log10();
                assert!(
                    (rms - expected).abs() < 0.01,
                    "solo RMS {rms} dBFS, expected {expected}"
                );
                saw_solo_rms = true;
            }
            next_source += u64::from(PACKET_FRAMES);
        }
        let reading = observation.lock().unwrap().codec_input.unwrap();
        assert_eq!(reading.quality, crate::status_meter::Quality::Valid);
        assert_eq!(reading.valid_samples, 19_200);
        assert_eq!(reading.source_generation, clock.stream());
        assert!(reading.end_sample > run_start && reading.end_sample <= next_source);
        assert_eq!(
            reading.clipped_samples, 0,
            "over-range samples reached the Opus encoder input"
        );
        let peak = reading.peak_dbfs.unwrap();
        if hot {
            assert!(peak < 0.0);
            // A flat-topped signal changes the ratio between its RMS and its peak.
            let expected = 20.0
                * (((VOICE * VOICE + TELEMETRY * TELEMETRY) / 2.0).sqrt() / (VOICE + TELEMETRY))
                    .log10();
            assert!((reading.rms_dbfs.unwrap() - peak - expected).abs() < 0.1);
            for hz in [1000.0, 1500.0] {
                let (mut re, mut im) = (0.0, 0.0);
                for (i, sample) in decoded.iter().enumerate() {
                    let phase = std::f64::consts::TAU * hz * i as f64 / 48_000.0;
                    re += f64::from(*sample) * phase.cos();
                    im += f64::from(*sample) * phase.sin();
                }
                assert!(
                    2.0 * re.hypot(im) / FRAMES as f64 > 0.1,
                    "{hz} Hz missing from received Opus"
                );
            }
        } else {
            assert!(saw_solo_rms);
            assert!((peak - 20.0 * VOICE.log10()).abs() < 0.01);
        }
    }
}

#[tokio::test]
async fn graph_and_burst_changes_start_new_frames_on_the_negotiated_track() {
    let (mut station, mut browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let provider = test_provider();
    let (mut playout, observation) = test_playout(&provider);
    let clock = Arc::new(SourceClock::new(Instant::now()));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(2 * FRAMES, 2).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock.clone(), egress);
    let mut cursor = 96_000;
    let mut write = |generation, burst, count, skipped| {
        cursor += skipped;
        let span = AudioSpan {
            generation,
            burst,
            source_start: cursor,
            stream: clock.stream(),
            born_ns: Some(clock.now_ns()),
        };
        assert_eq!(source.write(span, &[0.2; FRAMES][..count]), 0);
        cursor += count as u64;
        span
    };
    let mut send = || playout.send(&mut endpoint, &mut station, track).unwrap();
    let anchor = || observation.lock().unwrap().anchor.clone();

    // A partial frame from the preceding graph or burst must not prefix its successor.
    write(4, 7, FRAMES / 2, 0);
    let graph = write(5, 7, FRAMES, 0);
    observation.lock().unwrap().graph_generation = graph.generation;
    send();
    let first = anchor().unwrap();
    assert_eq!(first.source_sample.0, graph.source_start);
    write(5, 7, FRAMES / 2, 0);
    let burst = write(5, 8, FRAMES, 0);
    send();
    let second = anchor().unwrap();
    assert_eq!(second.source_sample.0, burst.source_start);
    assert_eq!(second.ssrc, first.ssrc);
    assert!(second.epoch.0 > first.epoch.0);

    // Audio advances before the status reader adopts the new graph generation.
    let next = write(6, 8, FRAMES, 0);
    send();
    assert!(anchor().is_none());
    observation.lock().unwrap().graph_generation = next.generation;
    let resumed = write(6, 8, FRAMES, FRAMES as u64);
    send();
    let last = anchor().unwrap();
    assert_eq!(last.source_sample.0, resumed.source_start);
    assert_eq!(last.ssrc, first.ssrc);
    assert!(last.epoch.0 > second.epoch.0);

    let mut packets = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while packets.len() < 4 {
            tokio::select! {
                event = station.next_event() => { event.unwrap(); }
                event = browser.next_event() => if let Event::RtpPacket(packet) = event.unwrap() {
                    assert_eq!(*packet.header.ssrc, first.ssrc);
                    packets.push(*packet.seq_no);
                }
            }
        }
    })
    .await
    .expect("the browser receives audio from all four runs");
    assert!(packets.windows(2).all(|pair| pair[1] == pair[0] + 1));
}

#[tokio::test]
async fn source_restart_discards_a_partial_frame_and_a_future_span_held_behind_it() {
    let (mut station, _browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let provider = test_provider();
    let (mut playout, observation) = test_playout(&provider);
    let clock = Arc::new(SourceClock::new(Instant::now()));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(2 * FRAMES, 2).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock.clone(), egress);
    let partial = AudioSpan {
        generation: 4,
        burst: 7,
        source_start: 96_000,
        stream: clock.stream(),
        born_ns: Some(clock.now_ns()),
    };
    let future = AudioSpan {
        source_start: partial.source_start + (FRAMES / 2) as u64,
        born_ns: Some(clock.now_ns() + 1_000_000_000),
        ..partial
    };
    assert_eq!(source.write(partial, &[0.4; FRAMES / 2]), 0);
    assert_eq!(source.write(future, &[0.4; FRAMES]), 0);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    assert_eq!(endpoint.egress.peek_span().unwrap().span, future);
    assert!(observation.lock().unwrap().anchor.is_none());

    clock.restart();
    let current = AudioSpan {
        source_start: future.source_start + FRAMES as u64,
        stream: clock.stream(),
        born_ns: Some(clock.now_ns()),
        ..future
    };
    assert_eq!(source.write(current, &[0.2; FRAMES]), 0);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    assert!(endpoint.egress.peek_span().is_none());
    let anchor = observation.lock().unwrap().anchor.clone().unwrap();
    assert_eq!(anchor.source_generation.0, current.stream);
    assert_eq!(anchor.source_sample.0, current.source_start);
    assert_eq!(anchor.time_ns.map(|t| t.0), current.born_ns);
}

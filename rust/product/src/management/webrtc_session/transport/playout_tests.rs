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

#[test]
fn unbound_data_channel_cannot_consume_a_bound_channel_budget() {
    let now = Instant::now();
    let mut rtc = webrtc::transport(now);
    let mut offer = rtc.sdp_api();
    let control = offer.add_channel("control".to_owned());
    let timing = offer.add_channel("timing".to_owned());
    let other = offer.add_channel("statistics".to_owned());
    let mut channels = DataChannels {
        ids: [Some(control), Some(timing)],
        window: now,
        received: [0; 2],
    };

    let ignored = |_| panic!("unbound or rejected messages must not reach a handler");
    let control_message = |slot| {
        assert_eq!(slot, 0);
        Ok(())
    };
    for _ in 0..DATA_MESSAGES_PER_SECOND[0] {
        channels.receive(other, now, ignored).unwrap();
        channels.receive(control, now, control_message).unwrap();
    }
    channels
        .receive(timing, now, |slot| {
            assert_eq!(slot, 1);
            Ok(())
        })
        .unwrap();
    assert_eq!(channels.receive(control, now, ignored), Err(()));

    let next = now + Duration::from_secs(1);
    channels.receive(other, next, ignored).unwrap();
    assert_eq!(channels.window, now);
    channels.receive(control, next, control_message).unwrap();
    assert_eq!(channels.received, [1, 0]);
}

#[test]
fn ready_track_rejects_unassociated_media_and_previous_packets() {
    let now = Instant::now();
    let mut rtc = webrtc::transport(now);
    let mut offer = rtc.sdp_api();
    let mid = offer.add_media(
        MediaKind::Audio,
        webrtc::Direction::SendRecv,
        None,
        None,
        None,
    );
    let other = offer.add_media(
        MediaKind::Audio,
        webrtc::Direction::SendRecv,
        None,
        None,
        None,
    );
    assert_ne!(mid, other);
    let track = ReadyTrack {
        since: now + Duration::from_millis(10),
        mid,
        payload: Pt::from(111),
    };

    for (at, source, expected) in [
        (Some(now), Some(mid), false),
        (Some(track.since), None, false),
        (Some(track.since), Some(other), false),
        (None, Some(other), false),
        (Some(track.since), Some(mid), true),
        (None, Some(mid), true),
    ] {
        let mut applied = false;
        track
            .receive(at, source, || {
                applied = true;
                Ok(())
            })
            .unwrap();
        assert_eq!(applied, expected);
    }
    assert_eq!(track.receive(None, Some(mid), || Err(())), Err(()));
}

thread_local! {
    pub(super) static BEFORE_OPUS_ENCODE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    pub(super) static BEFORE_RTP_HANDOFF: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

fn browser_audio_offer(direction: webrtc::Direction) -> (Rtc, Mid, SdpOffer, SdpPendingOffer) {
    audio_offer(webrtc::transport(Instant::now()), direction, None)
}

fn audio_offer(
    mut browser: Rtc,
    direction: webrtc::Direction,
    additional_track: Option<webrtc::Direction>,
) -> (Rtc, Mid, SdpOffer, SdpPendingOffer) {
    let mut change = browser.sdp_api();
    let mid = change.add_media(MediaKind::Audio, direction, None, None, None);
    if let Some(direction) = additional_track {
        change.add_media(MediaKind::Audio, direction, None, None, None);
    }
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
    let (mut browser, mid, offer, pending) =
        audio_offer(browser, webrtc::Direction::SendRecv, None);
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

struct RestoreRadioReady(usize);
impl Drop for RestoreRadioReady {
    fn drop(&mut self) {
        crate::fixture::RADIO_READY.store(self.0, Ordering::Release);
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

    // Starting from an address whose interface is absent is a local I/O error,
    // even though the browser supplied a normal, negotiable Opus offer.
    let missing: IpAddr = "192.0.2.254".parse().unwrap();
    assert_eq!(
        LoopbackSocket::bind((missing, 0)).unwrap_err().kind(),
        ErrorKind::AddrNotAvailable
    );
    let mut unavailable = Sessions::new(Arc::downgrade(&engine), missing, None).unwrap();
    unavailable
        .offer(work(key, &offer), revision, owner, until)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if let Some(receipt) = unavailable.next_receipt() {
            assert!(matches!(receipt, Receipt::Closed(closed) if closed == key));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "unbound media session did not close"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(unavailable.renew(key, until), Err(Fault::Gone));
    assert!(unavailable.next_receipt().is_none());

    // Losing one bind address does not prevent a fresh session on the live one.
    sessions
        .offer(work(key, &offer), revision, owner, until)
        .unwrap();
    let (_, recovered) = pending_answer(&mut sessions, key);
    sessions.close(key);
    require_socket_released(recovered);
}

#[test]
fn native_opus_open_refusal_retires_pending_media() {
    use std::env;

    const CHILD: &str = "RPTADV_TEST_WEBRTC_OPUS_OPEN_CHILD";
    const SELECTOR: &str = "management::webrtc_session::transport::playout_tests::native_opus_open_refusal_retires_pending_media";
    if env::var_os(CHILD).is_none() {
        // Select a constructor refusal or an unaudited backend version.
        crate::fixture::run_native_preload(
            SELECTOR,
            CHILD,
            r#"
#include <dlfcn.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>

typedef struct OpusEncoder OpusEncoder;
typedef struct OpusDecoder OpusDecoder;

static _Atomic unsigned refused_constructor;

unsigned rptadv_test_refuse_opus_open(unsigned constructor) {
    return atomic_exchange(&refused_constructor, constructor);
}

const char *opus_get_version_string(void) {
    if (atomic_load(&refused_constructor) == 3)
        return "unreviewed libopus";
    void *library = dlopen("libopus.so.0", RTLD_NOW | RTLD_LOCAL);
    if (!library)
        abort();
    const char *(*version)(void) = dlsym(library, "opus_get_version_string");
    if (!version)
        abort();
    const char *value = version();
    dlclose(library);
    return value;
}

static int refuse(unsigned constructor, int *error) {
    if (!atomic_compare_exchange_strong(&refused_constructor, &constructor, 0))
        return 0;
    if (error)
        *error = -7; /* OPUS_ALLOC_FAIL */
    return 1;
}

OpusEncoder *opus_encoder_create(int32_t rate, int channels, int application, int *error) {
    if (refuse(1, error))
        return NULL;
    void *library = dlopen("libopus.so.0", RTLD_NOW | RTLD_LOCAL);
    if (!library)
        abort();
    OpusEncoder *(*create)(int32_t, int, int, int *) = dlsym(library, "opus_encoder_create");
    if (!create)
        abort();
    OpusEncoder *state = create(rate, channels, application, error);
    dlclose(library);
    return state;
}

OpusDecoder *opus_decoder_create(int32_t rate, int channels, int *error) {
    if (refuse(2, error))
        return NULL;
    void *library = dlopen("libopus.so.0", RTLD_NOW | RTLD_LOCAL);
    if (!library)
        abort();
    OpusDecoder *(*create)(int32_t, int, int *) = dlsym(library, "opus_decoder_create");
    if (!create)
        abort();
    OpusDecoder *state = create(rate, channels, error);
    dlclose(library);
    return state;
}
"#,
        );
        return;
    }

    let process = libloading::os::unix::Library::this();
    // SAFETY: the child preloads the fixture above, whose exported function
    // exchanges the single pending refusal across the transport worker.
    let refuse = unsafe {
        process
            .get::<unsafe extern "C" fn(u32) -> u32>(b"rptadv_test_refuse_opus_open\0")
            .unwrap()
    };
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
    let owner = active.owners[&key.port];
    let mut sessions =
        Sessions::new(Arc::downgrade(&engine), "127.0.0.1".parse().unwrap(), None).unwrap();
    let [principal, _] = super::super::tests::principals();
    for (constructor, direction, offer_direction) in [
        (1, Direction::ReceiveOnly, webrtc::Direction::RecvOnly),
        (2, Direction::Transceive, webrtc::Direction::SendRecv),
    ] {
        let (_, _, offer, _) = browser_audio_offer(offer_direction);
        let approval = sessions
            .approve(
                &principal,
                key.port,
                direction,
                revision,
                owner,
                Instant::now(),
            )
            .unwrap();
        // SAFETY: the test fixture accepts only its two scalar constructor IDs.
        assert_eq!(unsafe { refuse(constructor) }, 0);
        sessions
            .offer(
                OfferWork {
                    key,
                    binding,
                    epochs: Arc::default(),
                    direction,
                    sdp: SecretBytes::new(offer.to_sdp_string().into_bytes()),
                },
                revision,
                owner,
                approval.until,
            )
            .unwrap();
        let observation = Arc::clone(&sessions.running[&key.session].observation);
        let (_, address) = pending_answer(&mut sessions, key);
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if let Some(receipt) = sessions.next_receipt() {
                assert!(matches!(receipt, Receipt::Closed(closed) if closed == key));
                break;
            }
            assert!(Instant::now() < deadline, "failed Opus setup did not close");
            thread::sleep(Duration::from_millis(2));
        }
        // SAFETY: zero only reads and clears the pending refusal. A nonzero
        // result means the expected real provider call never happened.
        assert_eq!(unsafe { refuse(0) }, 0);
        assert_eq!(observation.lock().unwrap().graph_generation, 0);
        assert_eq!(sessions.renew(key, approval.until), Err(Fault::Gone));
        assert!(sessions.next_receipt().is_none());
        require_socket_released(address);
    }
    drop(sessions);

    // Hold one unaudited version from startup through the offer. The real
    // decoder still opens, but a fresh instance cannot attest PCM origin.
    // SAFETY: three selects the stable version response in the fixture.
    assert_eq!(unsafe { refuse(3) }, 0);
    let mut sessions =
        Sessions::new(Arc::downgrade(&engine), "127.0.0.1".parse().unwrap(), None).unwrap();
    assert!(sessions.jitter.is_none());
    assert!(
        sessions
            .opus
            .decoder(receive::MAX_RTP_PAYLOAD)
            .is_ok_and(|decoder| !decoder.supports_provenance())
    );
    assert!(receive::open_provenance_decoder(&sessions.opus).is_err());
    let approve = |sessions: &mut Sessions, direction| {
        sessions.approve(
            &principal,
            key.port,
            direction,
            revision,
            owner,
            Instant::now(),
        )
    };
    assert!(matches!(
        approve(&mut sessions, Direction::Transceive),
        Err(Fault::Unavailable)
    ));
    let approval = approve(&mut sessions, Direction::ReceiveOnly).unwrap();
    let (mut browser, _, offer, pending) = browser_audio_offer(webrtc::Direction::RecvOnly);
    sessions
        .offer(
            OfferWork {
                key,
                binding,
                epochs: Arc::default(),
                direction: approval.direction,
                sdp: SecretBytes::new(offer.to_sdp_string().into_bytes()),
            },
            revision,
            owner,
            approval.until,
        )
        .unwrap();
    let (answer, address) = pending_answer(&mut sessions, key);
    browser.sdp_api().accept_answer(pending, answer).unwrap();
    assert_eq!(sessions.renew(key, approval.until), Ok(()));
    sessions.close(key);
    require_socket_released(address);
    // SAFETY: zero clears the fixture selection after the session retires.
    assert_eq!(unsafe { refuse(0) }, 3);
}

#[test]
fn transceive_restart_preserves_control_and_rejects_an_incompatible_timing_channel() {
    use webrtc::{RtpWrite, SeqNo};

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
    let mut rtc = Rtc::builder()
        .set_ice_lite(false)
        .set_fingerprint_verification(true)
        .set_rtp_mode(true)
        .clear_codecs()
        .enable_opus(true, false)
        .set_stats_interval(Some(Duration::from_millis(20)))
        .set_rtcp_report_interval_audio(Duration::from_millis(30))
        .build(Instant::now());
    let mut change = rtc.sdp_api();
    let mid = change.add_media(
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
        // The encrypted media transport can already exchange RTP and RTCP even
        // when the missing timing channel keeps Product's station route unready.
        let provider = test_provider();
        let mut encoded = vec![0; provider.encoder_bytes()];
        let count = provider
            .encoder()
            .unwrap()
            .encode(&[0.125; FRAMES], &mut encoded, false)
            .unwrap()
            .encoded_bytes;
        assert!(count > 0);
        encoded.truncate(count);
        let payload = browser.opus_payload(mid).unwrap();
        let first_sequence = 100_u64;
        let mut sent = 0_u32;
        let mut reported = false;
        let mut pace = interval(Duration::from_millis(20));
        pace.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let observation = tokio::time::sleep(Duration::from_millis(1250));
        tokio::pin!(observation);
        let mut retried = false;
        tokio::time::timeout(Duration::from_secs(7), async {
            loop {
                tokio::select! {
                    _ = &mut observation, if !retried || (reported && sent == 3) => {
                        if retried {
                            break;
                        }
                        // A normal retry in the next accounting window still cannot grant talk.
                        assert!(browser
                            .write_channel(ChannelKind::Control, false, request, 4096, 4096)
                            .unwrap());
                        retried = true;
                        observation.as_mut().reset(
                            tokio::time::Instant::now() + Duration::from_millis(200),
                        );
                    }
                    _ = pace.tick(), if sent < 3 => {
                        let packet = RtpWrite::new(
                            payload,
                            SeqNo::from(first_sequence + u64::from(sent)),
                            96_000 + sent * PACKET_FRAMES,
                            Instant::now(),
                            encoded.clone(),
                        );
                        browser.write_rtp(mid, packet).unwrap();
                        sent += 1;
                    }
                    event = browser.next_event() => match event.unwrap() {
                        Event::MediaEgressStats(stats) if stats.mid == mid => {
                            reported |= stats.remote.as_ref().is_some_and(|report| {
                                report.maximum_sequence_number >= SeqNo::from(first_sequence)
                            });
                        }
                        Event::ChannelData(_) | Event::RtpPacket(_)
                            | Event::Closed | Event::ChannelClose(_) => {
                            panic!("unready transport must stay open without a grant or station audio");
                        }
                        _ => {}
                    }
                }
            }
        })
        .await
        .expect("the controller's RTCP receiver report confirms early Opus delivery");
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
fn receive_only_session_closes_on_an_incompatible_or_second_audio_track() {
    use webrtc::Direction::{RecvOnly, SendRecv};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut engine = Some(session_engine());
    let mut stop = Some(StopFixture);
    let station = Arc::downgrade(engine.as_ref().unwrap());
    let active = engine.as_ref().unwrap().modular_observed();
    let revision = active.active_revision.as_deref().unwrap();
    let key = WorkKey {
        session: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
        port: LOCAL.parse().unwrap(),
        ice_generation: 1,
    };
    let owner = active.owners[&key.port];
    let mut sessions = Sessions::new(station.clone(), "127.0.0.1".parse().unwrap(), None).unwrap();
    let [principal, _] = super::super::tests::principals();
    let executor = runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // Reject a mismatched direction, an audio offer without Opus, and a second audio track.
    for (first, second, opus) in [
        (SendRecv, None, true),
        (RecvOnly, None, false),
        (RecvOnly, Some(RecvOnly), true),
    ] {
        let rtc = if opus {
            webrtc::transport(Instant::now())
        } else {
            Rtc::builder()
                .set_fingerprint_verification(true)
                .set_rtp_mode(true)
                .clear_codecs()
                .enable_pcmu(true, false)
                .build(Instant::now())
        };
        let (mut rtc, _, offer, pending) = audio_offer(rtc, first, second);
        let approval = sessions
            .approve(
                &principal,
                key.port,
                Direction::ReceiveOnly,
                revision,
                owner,
                Instant::now(),
            )
            .unwrap();
        let work = OfferWork {
            key,
            binding: "00000000-0000-4000-8000-000000000003".parse().unwrap(),
            epochs: Arc::new(AtomicU64::new(0)),
            direction: approval.direction,
            sdp: SecretBytes::new(offer.to_sdp_string().into_bytes()),
        };
        let offered = sessions.offer(work, revision, owner, approval.until);
        if !opus {
            assert_eq!(offered, Err(Fault::Invalid));
            assert!(!sessions.running.contains_key(&key.session));
            assert!(sessions.next_receipt().is_none());
            continue;
        }
        offered.unwrap();
        let (answer, candidate) = pending_answer_candidate(&mut sessions, key);
        let address = candidate.addr();
        let running = &sessions.running[&key.session];
        let progress = Arc::clone(&running.progress);
        let canceled = Arc::clone(&running.closed);
        let notice = second
            .is_some()
            .then(|| pause_transport_at(key, Checkpoint::SetupNotice));
        rtc.sdp_api().accept_answer(pending, answer).unwrap();
        executor.block_on(async {
            let mut browser =
                UdpDriver::new(rtc, UdpSocket::bind(("127.0.0.1", 0)).await.unwrap()).unwrap();
            exchange_candidate(&mut sessions, &mut browser, key, candidate);
            if let Some((mut held, resume)) = notice {
                let reached = tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        tokio::select! {
                            result = &mut held => break result,
                            event = browser.next_event() => assert!(!matches!(
                                event.unwrap(), Event::ChannelData(_)
                            )),
                        }
                    }
                })
                .await;
                drop(TRANSPORT_PAUSE.lock().unwrap().take());
                reached
                    .expect("the rejected setup reached its notice")
                    .unwrap();
                assert_eq!(progress.load(Ordering::Acquire), 3);

                // The setup failed before shutdown. Let the checked station owner
                // drain before the independent transport worker can notify it.
                drop(stop.take());
                drop(engine.take());
                assert!(station.upgrade().is_none());
                assert!(!canceled.load(Ordering::Acquire));
                let (checked, finish) = pause_transport_at(key, Checkpoint::SetupNoticeChecked);
                resume.send(()).unwrap();
                let checked = tokio::time::timeout(Duration::from_secs(5), checked).await;
                drop(TRANSPORT_PAUSE.lock().unwrap().take());
                checked
                    .expect("the worker checked the station owner")
                    .unwrap();
                assert!(!canceled.load(Ordering::Acquire));
                finish.send(()).unwrap();
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match sessions.next_receipt() {
                        Some(Receipt::CandidateAccepted(accepted)) => {
                            assert_eq!(accepted.offer, key)
                        }
                        Some(Receipt::Closed(closed)) => {
                            assert_eq!(closed, key);
                            break;
                        }
                        Some(_) => {
                            panic!("incompatible audio must close before station attachment")
                        }
                        None => {}
                    }
                    tokio::select! {
                        event = browser.next_event() => {
                            assert!(!matches!(event.unwrap(), Event::ChannelData(_)));
                        }
                        _ = tokio::time::sleep(Duration::from_millis(2)) => {}
                    }
                }
            })
            .await
            .expect("negotiated audio must be rejected before the setup timeout");
        });
        assert_eq!(
            progress.load(Ordering::Acquire),
            3,
            "DTLS completed without station admission"
        );
        assert_eq!(sessions.renew(key, approval.until), Err(Fault::Gone));
        require_socket_released(address);
    }
}

#[test]
fn browser_close_retires_attached_audio() {
    check_browser_close(false, None, false);
}

#[test]
fn refused_relay_keeps_direct_audio_available_through_graceful_close() {
    check_browser_close(true, None, false);
}

#[test]
fn rejected_video_keeps_the_negotiated_audio_route() {
    check_browser_close(false, Some(MediaKind::Video), false);
}

#[test]
fn rejected_audio_keeps_the_negotiated_audio_route() {
    check_browser_close(false, Some(MediaKind::Audio), false);
}

#[test]
fn rejected_optional_data_channel_keeps_the_station_audio_route() {
    check_browser_close(false, None, true);
}

fn check_browser_close(refuse_relay: bool, extra_media: Option<MediaKind>, extra_channel: bool) {
    use str0m::net::{Protocol, Receive};
    use webrtc::{Input, Output};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let engine = session_engine();
    let _stop = StopFixture;
    let active = engine.modular_observed();
    let revision = active.active_revision.as_deref().unwrap();
    let key = WorkKey {
        session: "00000000-0000-4000-8000-000000000048".parse().unwrap(),
        port: LOCAL.parse().unwrap(),
        ice_generation: 1,
    };
    let binding: Id = "00000000-0000-4000-8000-000000000003".parse().unwrap();
    let owner = active.owners[&key.port];
    let relay = refuse_relay.then(|| std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap());
    let turn = relay
        .as_ref()
        .map(|listener| TurnAccess::fixture_local_tcp(listener.local_addr().unwrap()));
    let mut sessions =
        Sessions::new(Arc::downgrade(&engine), "127.0.0.1".parse().unwrap(), turn).unwrap();
    let refused = relay.map(|listener| {
        listener.set_nonblocking(true).unwrap();
        sessions.executor.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (connection, peer) =
                tokio::time::timeout(Duration::from_secs(2), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
            drop(connection);
            peer
        })
    });
    let [principal, _] = super::super::tests::principals();
    let approval = sessions
        .approve(
            &principal,
            key.port,
            Direction::ReceiveOnly,
            revision,
            owner,
            Instant::now(),
        )
        .unwrap();
    let mut browser = if let Some(kind) = extra_media {
        Rtc::builder()
            .set_fingerprint_verification(true)
            .set_rtp_mode(true)
            .clear_codecs()
            .enable_opus(true, false)
            .enable_vp8(kind == MediaKind::Video)
            .enable_pcmu(kind == MediaKind::Audio, false)
            .build(Instant::now())
    } else {
        webrtc::transport(Instant::now())
    };
    let mut change = browser.sdp_api();
    let audio_mid = change.add_media(
        MediaKind::Audio,
        webrtc::Direction::RecvOnly,
        None,
        None,
        None,
    );
    let extra_mid = extra_media
        .map(|kind| change.add_media(kind, webrtc::Direction::RecvOnly, None, None, None));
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
            label: label.to_owned(),
            protocol: webrtc::CHANNEL_PROTOCOL.into(),
            ordered,
            reliability,
            negotiated: None,
        });
    }
    let extra_channel = extra_channel.then(|| {
        change.add_channel_with_config(ChannelConfig {
            label: "statistics".into(),
            protocol: String::new(),
            ordered: true,
            reliability: Reliability::Reliable,
            negotiated: None,
        })
    });
    let (offer, pending) = change.apply().unwrap();
    let offer = if extra_media == Some(MediaKind::Audio) {
        use str0m::format::Codec;

        // str0m's offer builder shares the codec list across all audio m-lines.
        let mut description = (*offer).clone();
        let extra = description
            .media_lines
            .iter_mut()
            .find(|line| Some(line.mid()) == extra_mid)
            .unwrap();
        let pcmu = extra
            .rtp_params()
            .into_iter()
            .find(|params| params.spec().codec == Codec::PCMU)
            .unwrap()
            .pt();
        extra.pts = vec![pcmu];
        let mapping = format!("a=rtpmap:{pcmu} ");
        extra.attrs.retain(|attribute| {
            let text = zeroize::Zeroizing::new(attribute.to_string());
            text.starts_with(&mapping)
                || !["a=rtpmap:", "a=fmtp:", "a=rtcp-fb:"]
                    .iter()
                    .any(|format| text.starts_with(format))
        });
        SdpOffer::from(description)
    } else {
        offer
    };
    let work = OfferWork {
        key,
        binding,
        epochs: Arc::new(AtomicU64::new(0)),
        direction: approval.direction,
        sdp: SecretBytes::new(offer.to_sdp_string().into_bytes()),
    };
    sessions
        .offer(work, revision, owner, approval.until)
        .unwrap();
    let (answer, candidate) = pending_answer_candidate(&mut sessions, key);
    let address = candidate.addr();
    if let Some(extra_mid) = extra_mid {
        let offered_mids: Vec<_> = offer.media_lines.iter().map(|line| line.mid()).collect();
        let answered_mids: Vec<_> = answer.media_lines.iter().map(|line| line.mid()).collect();
        assert_eq!(answered_mids, offered_mids);
        assert!(
            answer
                .media_lines
                .iter()
                .any(|line| line.mid() == audio_mid && !line.disabled)
        );
        let offered = offer
            .media_lines
            .iter()
            .find(|line| line.mid() == extra_mid)
            .unwrap();
        let disabled = answer
            .media_lines
            .iter()
            .find(|line| line.mid() == extra_mid)
            .unwrap();
        assert!(disabled.disabled);
        assert_eq!(disabled.pts, offered.pts[..1]);
    }
    browser.sdp_api().accept_answer(pending, answer).unwrap();
    runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            if let Some(refused) = refused {
                assert!(refused.await.unwrap().ip().is_loopback());
            }
            let socket = UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
            let local = socket.local_addr().unwrap();
            let host = Candidate::host(local, "udp").unwrap();
            let candidate_text = host.to_sdp_string();
            browser.add_local_candidate(host).unwrap();
            browser.add_remote_candidate(candidate);
            for (sequence, contents) in [
                (0, Some(SecretBytes::new(candidate_text.into_bytes()))),
                (1, None),
            ] {
                sessions
                    .candidate(CandidateWork {
                        key: CandidateKey { offer: key, sequence },
                        contents,
                    })
                    .unwrap();
            }
            let mut data = [0; 2048];
            let mut attached = false;
            let mut ready = false;
            let mut extra_closed = extra_channel.is_none();
            let mut closing = false;
            browser.handle_input(Input::Timeout(Instant::now())).unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let receipt = if closing && !sessions.running[&key.session].commands.is_closed() {
                        None
                    } else {
                        if closing {
                            assert_eq!(
                                sessions.candidate(CandidateWork {
                                    key: CandidateKey { offer: key, sequence: 64 },
                                    contents: None,
                                }),
                                Err(Fault::Gone)
                            );
                        }
                        sessions.next_receipt()
                    };
                    match receipt {
                        Some(Receipt::CandidateAccepted(candidate)) => assert_eq!(candidate.offer, key),
                        Some(Receipt::Attached(current)) => {
                            assert_eq!(current, key);
                            attached = true;
                        }
                        Some(Receipt::Closed(current)) => {
                            assert_eq!(current, key);
                            assert!(attached && closing);
                            break;
                        }
                        Some(_) => panic!("unexpected receipt after signaling"),
                        None => {}
                    }
                    match browser.poll_output().unwrap() {
                        Output::Transmit(packet) => {
                            socket.send_to(&packet.contents, packet.destination).await.unwrap();
                        }
                        Output::Event(Event::ChannelData(data)) => {
                            assert_eq!(Control::decode(&data.data), Some(Control::Ready {
                                binding: binding.to_string(),
                                ice_generation: webrtc::channel::Coordinate(key.ice_generation),
                            }));
                            ready = true;
                        }
                        Output::Event(Event::ChannelClose(id)) if Some(id) == extra_channel => {
                            extra_closed = true;
                        }
                        Output::Event(_) => {}
                        Output::Timeout(deadline) => {
                            if ready && extra_closed && !closing {
                                browser.close().unwrap();
                                closing = true;
                                continue;
                            }
                            let wake = deadline.min(Instant::now() + Duration::from_millis(5));
                            tokio::select! {
                                packet = socket.recv_from(&mut data) => {
                                    let (size, source) = packet.unwrap();
                                    assert_eq!(source, address);
                                    let received = Receive::new(Protocol::Udp, source, local, &data[..size]).unwrap();
                                    browser.handle_input(Input::Receive(Instant::now(), received)).unwrap();
                                }
                                _ = tokio::time::sleep_until(wake.into()) => {
                                    browser.handle_input(Input::Timeout(Instant::now())).unwrap();
                                }
                            }
                        }
                    }
                }
            })
            .await
            .expect("a real browser close must release the attached station");
        });
    assert_eq!(sessions.renew(key, approval.until), Err(Fault::Gone));
    require_socket_released(address);
}

#[test]
fn early_control_and_opus_wait_for_the_station_route() {
    use webrtc::{RtpWrite, SeqNo, channel::Coordinate};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let engine = session_engine();
    let _stop = StopFixture;
    let active = engine.modular_observed();
    let revision = active.active_revision.as_deref().unwrap();
    let key = WorkKey {
        session: "00000000-0000-4000-8000-00000000004e".parse().unwrap(),
        port: LOCAL.parse().unwrap(),
        ice_generation: 1,
    };
    let owner = active.owners[&key.port];
    let binding = "00000000-0000-4000-8000-000000000003".parse().unwrap();
    let mut sessions =
        Sessions::new(Arc::downgrade(&engine), "127.0.0.1".parse().unwrap(), None).unwrap();
    let [principal, _] = super::super::tests::principals();
    let approval = sessions
        .approve(
            &principal,
            key.port,
            Direction::Transceive,
            revision,
            owner,
            Instant::now(),
        )
        .unwrap();
    // Leave the timing channel unopened, so the negotiated Opus track and control
    // channel can send data before the station begins its audio graph handoff.
    let browser = Rtc::builder()
        .set_ice_lite(false)
        .set_fingerprint_verification(true)
        .set_rtp_mode(true)
        .clear_codecs()
        .enable_opus(true, false)
        .set_rtcp_report_interval_audio(Duration::from_millis(30))
        .build(Instant::now());
    let (mut rtc, mid, offer, pending) = audio_offer(browser, webrtc::Direction::SendRecv, None);
    sessions
        .offer(
            OfferWork {
                key,
                binding,
                epochs: Arc::new(AtomicU64::new(0)),
                direction: approval.direction,
                sdp: SecretBytes::new(offer.to_sdp_string().into_bytes()),
            },
            revision,
            owner,
            approval.until,
        )
        .unwrap();
    let (answer, candidate) = pending_answer_candidate(&mut sessions, key);
    let address = candidate.addr();
    rtc.sdp_api().accept_answer(pending, answer).unwrap();
    let progress = Arc::clone(&sessions.running[&key.session].progress);
    runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut browser =
                UdpDriver::new(rtc, UdpSocket::bind(("127.0.0.1", 0)).await.unwrap()).unwrap();
            exchange_candidate(&mut sessions, &mut browser, key, candidate);
            let wait = Duration::from_secs(5);
            let control = tokio::time::timeout(wait, async {
                loop {
                    if let Event::ChannelOpen(id, _) = browser.next_event().await.unwrap() {
                        assert_eq!(
                            browser.bind_channel(id, TIMING_LIFETIME_MS),
                            Some(ChannelKind::Control)
                        );
                        break id;
                    }
                }
            })
            .await
            .expect("the browser opened only its control channel");

            async fn selected(
                browser: &mut UdpDriver,
                mut arrived: tokio::sync::oneshot::Receiver<()>,
            ) {
                let result = tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        tokio::select! {
                            receipt = &mut arrived => break receipt,
                            event = browser.next_event() => assert!(!matches!(
                                event.unwrap(), Event::ChannelData(_) | Event::Closed
                            )),
                        }
                    }
                })
                .await;
                drop(TRANSPORT_PAUSE.lock().unwrap().take());
                result
                    .expect("the native worker selected the early event")
                    .unwrap();
            }

            let talk = Control::RequestObservedTalk {
                ice_generation: Coordinate(key.ice_generation),
            }
            .encode()
            .unwrap();
            let (arrived, resume) = pause_transport_at(key, Checkpoint::ControlMessage);
            assert!(
                browser
                    .write_channel(ChannelKind::Control, false, &talk, 4096, 4096)
                    .unwrap()
            );
            selected(&mut browser, arrived).await;
            resume.send(()).unwrap();

            let provider = test_provider();
            let mut encoded = vec![0; provider.encoder_bytes()];
            let mut encoder = provider.encoder().unwrap();
            let frame = encoder.encode(&[0.1; FRAMES], &mut encoded, false).unwrap();
            assert_eq!(frame.packet_frames, PACKET_FRAMES);
            encoded.truncate(frame.encoded_bytes);
            let payload = browser.opus_payload(mid).unwrap();
            let (arrived, resume) = pause_transport_at(key, Checkpoint::RtpPacket);
            browser
                .write_rtp(
                    mid,
                    RtpWrite::new(
                        payload,
                        SeqNo::from(100_u64),
                        96_000,
                        Instant::now(),
                        encoded,
                    ),
                )
                .unwrap();
            selected(&mut browser, arrived).await;
            let (report, release_report) = pause_transport_at(key, Checkpoint::SenderFeedback);
            resume.send(()).unwrap();
            selected(&mut browser, report).await;
            release_report.send(()).unwrap();

            // The reliable channel provides a following event after the RTP and RTCP guards.
            let (arrived, resume) = pause_transport_at(key, Checkpoint::ControlMessage);
            assert!(
                browser
                    .write_channel(ChannelKind::Control, false, &talk, 4096, 4096)
                    .unwrap()
            );
            selected(&mut browser, arrived).await;
            resume.send(()).unwrap();
            assert_eq!(progress.load(Ordering::Acquire), 3);
            {
                let observed = sessions.running[&key.session].observation.lock().unwrap();
                assert!(observed.sender_rate.is_none());
                assert!(observed.decoded.is_none());
            }
            let clock = engine.clock();
            engine
                .run(move |host| {
                    let live = host.live_domain(&[(key.port, owner)].into(), clock)?;
                    assert!(!live.ports[&key.port].webrtc.contains_key(&binding));
                    Ok(())
                })
                .unwrap();
            browser.close_channel(control);
            tokio::time::timeout(wait, async {
                loop {
                    match sessions.next_receipt() {
                        Some(Receipt::CandidateAccepted(candidate)) => {
                            assert_eq!(candidate.offer, key)
                        }
                        Some(Receipt::Closed(closed)) => {
                            assert_eq!(closed, key);
                            break;
                        }
                        Some(_) => panic!("early media did not have a station attachment"),
                        None => {}
                    }
                    tokio::select! {
                        event = browser.next_event() => {
                            assert!(!matches!(event.unwrap(), Event::ChannelData(_)));
                        }
                        _ = tokio::time::sleep(Duration::from_millis(2)) => {}
                    }
                }
            })
            .await
            .expect("closing the early control channel releases the transport");
        });
    assert_eq!(sessions.renew(key, approval.until), Err(Fault::Gone));
    require_socket_released(address);
}

#[derive(PartialEq, Eq)]
pub(super) enum Checkpoint {
    PacedRoute,
    TakeEndpoint,
    PacedEndpoint,
    StationOwner,
    StationAdmission,
    AdmissionResult,
    ControlMessage,
    RtpPacket,
    SenderFeedback,
    SetupNotice,
    SetupNoticeChecked,
}

struct TransportPause {
    key: WorkKey,
    checkpoint: Checkpoint,
    entered: tokio::sync::oneshot::Sender<()>,
    resume: tokio::sync::oneshot::Receiver<()>,
}

static TRANSPORT_PAUSE: Mutex<Option<TransportPause>> = Mutex::new(None);

fn pause_transport_at(
    key: WorkKey,
    checkpoint: Checkpoint,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (entered, held) = tokio::sync::oneshot::channel();
    let (resume, release) = tokio::sync::oneshot::channel();
    assert!(
        TRANSPORT_PAUSE
            .lock()
            .unwrap()
            .replace(TransportPause {
                key,
                checkpoint,
                entered,
                resume: release,
            })
            .is_none()
    );
    (held, resume)
}

pub(super) async fn wait_at_transport_checkpoint(key: WorkKey, checkpoint: Checkpoint) {
    let pause = {
        let mut slot = TRANSPORT_PAUSE.lock().unwrap();
        if slot
            .as_ref()
            .is_none_or(|pause| pause.key != key || pause.checkpoint != checkpoint)
        {
            return;
        }
        slot.take().unwrap()
    };
    if pause.entered.send(()).is_ok() {
        // Stopping the real fixture can consume its five-second drain budget.
        // Keep the shutdown checkpoints bounded separately.
        let seconds = if matches!(
            checkpoint,
            Checkpoint::SetupNotice | Checkpoint::StationOwner
        ) {
            10
        } else {
            5
        };
        let _ = tokio::time::timeout(Duration::from_secs(seconds), pause.resume).await;
    }
}

enum AdmissionChange {
    Restart,
    RestartWhilePacing,
    RestartBeforeFirstEndpoint,
    HoldRadioConfirmation,
    ReattachTransceiver,
    ReattachWithoutRadioCallbacks,
    ReceiveOnlyTalkRequest,
    RestartWithControl,
    RestartWithRtp,
    RestartWithSenderFeedback,
    InhibitWithSenderFeedback,
    RemoveWhilePacing,
    RemoveWhileControlSelected,
    Remove,
    RemoveAfterHostAdmitted,
    Expire,
    ExpireWhilePacing,
    ReplaceStation,
    ReplaceWhileControlSelected,
    ReplaceWhilePacing,
    LoseStationOwner,
    Inhibit,
    InhibitWhilePacing,
    ControlBudget,
}

#[test]
fn restart_during_station_admission_attaches_only_the_new_generation() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::Restart);
}

#[test]
fn restart_during_a_pacing_turn_preserves_the_transport() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::RestartWhilePacing);
}

#[test]
fn restart_before_the_first_endpoint_take_preserves_only_the_successor_route() {
    check_pending_station_admission(
        Direction::ReceiveOnly,
        AdmissionChange::RestartBeforeFirstEndpoint,
    );
}

#[test]
fn receive_only_session_waits_for_the_station_to_confirm_its_media_endpoint() {
    check_pending_station_admission(
        Direction::ReceiveOnly,
        AdmissionChange::HoldRadioConfirmation,
    );
}

#[test]
fn active_transceiver_ice_restart_readmits_the_radio_graph() {
    check_pending_station_admission(Direction::Transceive, AdmissionChange::ReattachTransceiver);
}

#[test]
fn station_that_cannot_replace_its_graph_closes_the_restarted_session() {
    check_pending_station_admission(
        Direction::Transceive,
        AdmissionChange::ReattachWithoutRadioCallbacks,
    );
}

#[test]
fn receive_only_transport_ignores_a_talk_request_and_keeps_its_route() {
    check_pending_station_admission(
        Direction::ReceiveOnly,
        AdmissionChange::ReceiveOnlyTalkRequest,
    );
}

#[test]
fn restart_ignores_a_talk_request_selected_on_the_retired_transport() {
    check_pending_station_admission(Direction::Transceive, AdmissionChange::RestartWithControl);
}

#[test]
fn restart_ignores_opus_selected_on_the_retired_transport() {
    check_pending_station_admission(Direction::Transceive, AdmissionChange::RestartWithRtp);
}

#[test]
fn restart_discards_a_selected_sender_report_and_clears_its_rate() {
    check_pending_station_admission(
        Direction::Transceive,
        AdmissionChange::RestartWithSenderFeedback,
    );
}

#[test]
fn controller_inhibit_discards_a_selected_sender_report() {
    check_pending_station_admission(
        Direction::Transceive,
        AdmissionChange::InhibitWithSenderFeedback,
    );
}

#[test]
fn closing_during_a_pacing_turn_releases_the_transport() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::RemoveWhilePacing);
}

#[test]
fn closing_during_a_selected_control_message_releases_the_transport() {
    check_pending_station_admission(
        Direction::ReceiveOnly,
        AdmissionChange::RemoveWhileControlSelected,
    );
}

#[test]
fn attached_transceiver_publishes_the_negotiated_senders_relative_clock() {
    check_pending_station_admission(Direction::Transceive, AdmissionChange::Restart);
}

#[test]
fn removing_a_session_during_station_admission_releases_its_transport() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::Remove);
}

#[test]
fn authorization_expiry_during_station_admission_releases_its_transport() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::Expire);
}

#[test]
fn authorization_expiry_during_a_selected_pacing_turn_retires_the_route() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::ExpireWhilePacing);
}

#[test]
fn station_revision_change_retires_pending_webrtc_attachment() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::ReplaceStation);
}

#[test]
fn station_adoption_closes_an_attached_transport_after_a_selected_control_message() {
    check_pending_station_admission(
        Direction::ReceiveOnly,
        AdmissionChange::ReplaceWhileControlSelected,
    );
}

#[test]
fn controller_inhibit_releases_an_attached_receive_only_transport() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::Inhibit);
}

#[test]
fn controller_inhibit_stops_a_selected_pacing_turn() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::InhibitWhilePacing);
}

#[test]
fn controller_accepts_the_control_budget_then_retires_the_transport() {
    check_pending_station_admission(Direction::Transceive, AdmissionChange::ControlBudget);
}

#[test]
fn station_shutdown_before_owner_upgrade_releases_the_pending_webrtc_transport() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::LoseStationOwner);
}

#[test]
fn station_adoption_revokes_an_already_selected_pacing_turn() {
    check_pending_station_admission(Direction::ReceiveOnly, AdmissionChange::ReplaceWhilePacing);
}

async fn require_station_transport_closed(sessions: &mut Sessions, key: WorkKey, wait: Duration) {
    tokio::time::timeout(wait, async {
        loop {
            match sessions.next_receipt() {
                Some(Receipt::CandidateAccepted(candidate)) => assert_eq!(candidate.offer, key),
                Some(Receipt::Closed(closed)) => {
                    assert_eq!(closed, key);
                    break;
                }
                Some(_) => panic!("the revoked station route must not announce another attachment"),
                None => tokio::time::sleep(Duration::from_millis(2)).await,
            }
        }
    })
    .await
    .expect("the native worker must release the retired station transport");
}

#[test]
fn removal_after_station_admission_never_reports_ready() {
    check_pending_station_admission(
        Direction::ReceiveOnly,
        AdmissionChange::RemoveAfterHostAdmitted,
    );
}

fn check_pending_station_admission(direction: Direction, admission_change: AdmissionChange) {
    use std::sync::mpsc::sync_channel;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // Both radio callbacks must adopt each graph before another replacement can retire it.
    let running_radio = !matches!(
        admission_change,
        AdmissionChange::ReattachWithoutRadioCallbacks
    );
    let _radio_ready = RestoreRadioReady(
        crate::fixture::RADIO_READY.swap(usize::from(running_radio), Ordering::AcqRel),
    );
    let hold_radio_confirmation =
        matches!(admission_change, AdmissionChange::HoldRadioConfirmation);
    if hold_radio_confirmation {
        crate::lifecycle::SKIP_TICKER_THREAD.store(true, Ordering::Release);
    }
    let engine = session_engine();
    let stop = StopFixture;
    let active = engine.modular_observed();
    let revision = active.active_revision.as_deref().unwrap();
    let session = match admission_change {
        AdmissionChange::RestartWhilePacing => "00000000-0000-4000-8000-000000000042",
        AdmissionChange::RestartBeforeFirstEndpoint => "00000000-0000-4000-8000-000000000055",
        AdmissionChange::HoldRadioConfirmation => "00000000-0000-4000-8000-000000000052",
        AdmissionChange::ReattachTransceiver => "00000000-0000-4000-8000-00000000004a",
        AdmissionChange::ReattachWithoutRadioCallbacks => "00000000-0000-4000-8000-00000000004b",
        AdmissionChange::ReceiveOnlyTalkRequest => "00000000-0000-4000-8000-00000000004c",
        AdmissionChange::RemoveWhilePacing => "00000000-0000-4000-8000-000000000043",
        AdmissionChange::RemoveWhileControlSelected => "00000000-0000-4000-8000-000000000051",
        AdmissionChange::RemoveAfterHostAdmitted => "00000000-0000-4000-8000-00000000005a",
        AdmissionChange::ReplaceStation => "00000000-0000-4000-8000-000000000044",
        AdmissionChange::ReplaceWhileControlSelected => "00000000-0000-4000-8000-00000000004d",
        AdmissionChange::RestartWithControl => "00000000-0000-4000-8000-000000000045",
        AdmissionChange::RestartWithRtp => "00000000-0000-4000-8000-000000000046",
        AdmissionChange::RestartWithSenderFeedback => "00000000-0000-4000-8000-000000000049",
        AdmissionChange::InhibitWithSenderFeedback => "00000000-0000-4000-8000-000000000054",
        AdmissionChange::InhibitWhilePacing => "00000000-0000-4000-8000-000000000047",
        AdmissionChange::ReplaceWhilePacing => "00000000-0000-4000-8000-00000000004f",
        AdmissionChange::LoseStationOwner => "00000000-0000-4000-8000-000000000050",
        _ => "00000000-0000-4000-8000-000000000001",
    };
    let key = WorkKey {
        session: session.parse().unwrap(),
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
        direction,
        sdp: SecretBytes::new(offer.to_sdp_string().into_bytes()),
    };
    let mut sessions =
        Sessions::new(Arc::downgrade(&engine), "127.0.0.1".parse().unwrap(), None).unwrap();
    let [principal, _] = super::super::tests::principals();
    let until = sessions
        .approve(
            &principal,
            key.port,
            direction,
            revision,
            owner,
            Instant::now(),
        )
        .unwrap()
        .until;
    let mut rtc = if direction == Direction::Transceive {
        Rtc::builder()
            .set_ice_lite(false)
            .set_fingerprint_verification(true)
            .set_rtp_mode(true)
            .clear_codecs()
            .enable_opus(true, false)
            .set_rtcp_report_interval_audio(Duration::from_millis(30))
            .build(Instant::now())
    } else {
        webrtc::transport(Instant::now())
    };
    let mut change = rtc.sdp_api();
    let mid = change.add_media(
        MediaKind::Audio,
        match direction {
            Direction::ReceiveOnly => webrtc::Direction::RecvOnly,
            Direction::Transceive => webrtc::Direction::SendRecv,
        },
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

    let executor = runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    if matches!(admission_change, AdmissionChange::LoseStationOwner) {
        let station = Arc::downgrade(&engine);
        let (mut selected, resume) = pause_transport_at(key, Checkpoint::StationOwner);
        executor.block_on(async {
            let mut browser =
                UdpDriver::new(rtc, UdpSocket::bind(("127.0.0.1", 0)).await.unwrap()).unwrap();
            exchange_candidate(&mut sessions, &mut browser, key, candidate);
            let wait = Duration::from_secs(5);
            let result = tokio::time::timeout(wait, async {
                loop {
                    tokio::select! {
                        receipt = &mut selected => break receipt,
                        event = browser.next_event() => {
                            assert!(!matches!(event.unwrap(), Event::ChannelData(_) | Event::Closed));
                        }
                    }
                }
            }).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            result.expect("the worker selected the first station admission turn").unwrap();
            assert_eq!(progress.load(Ordering::Acquire), 3);

            drop(stop);
            drop(engine);
            assert!(station.upgrade().is_none());
            resume.send(()).unwrap();
            require_station_transport_closed(&mut sessions, key, wait).await;
            assert_eq!(progress.load(Ordering::Acquire), 3);
        });
        assert_eq!(sessions.renew(key, until), Err(Fault::Gone));
        require_socket_released(address);
        return;
    }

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

    executor.block_on(async {
        let mut browser =
            UdpDriver::new(rtc, UdpSocket::bind(("127.0.0.1", 0)).await.unwrap()).unwrap();
        let wait = Duration::from_secs(5);
        let expiry = matches!(admission_change, AdmissionChange::Expire).then(|| {
            let deadline = Instant::now() + wait + Duration::from_secs(1);
            sessions.renew(key, deadline).unwrap();
            deadline
        });
        let station_change = matches!(admission_change, AdmissionChange::ReplaceStation)
            .then(|| pause_transport_at(key, Checkpoint::StationAdmission));
        exchange_candidate(&mut sessions, &mut browser, key, candidate);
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

        if expiry.is_some() || station_change.is_some() {
            if let Some(expiry) = expiry {
                // The queued station operation must still check its lease.
                tokio::time::sleep_until(expiry.into()).await;
            }
            resume.send(()).unwrap();
            blocked.join().unwrap().unwrap();
            if let Some((held, release)) = station_change {
                let result = tokio::time::timeout(wait, held).await;
                drop(TRANSPORT_PAUSE.lock().unwrap().take());
                result.expect("the station call has not been submitted").unwrap();
                adopt_renamed_station(&engine, revision, wait);
                release.send(()).unwrap();
            }
            tokio::time::timeout(wait, async {
                loop {
                    if let Some(receipt) = sessions.next_receipt() {
                        assert!(matches!(receipt, Receipt::Closed(closed) if closed == key));
                        break;
                    }
                    tokio::select! {
                        event = browser.next_event() => assert!(!matches!(
                            event.unwrap(),
                            Event::ChannelData(_) | Event::RtpPacket(_)
                        )),
                        _ = tokio::time::sleep(Duration::from_millis(2)) => {}
                    }
                }
            })
            .await
            .expect("stale station admission must retire the session without Ready");
            assert_eq!(progress.load(Ordering::Acquire), 4);
            return;
        }

        if matches!(admission_change, AdmissionChange::Remove) {
            // Remove the selected session while its real station call is still pending.
            sessions.close(key);
            assert_eq!(sessions.renew(key, until), Err(Fault::Gone));
            resume.send(()).unwrap();
            blocked.join().unwrap().unwrap();
            assert!(sessions.next_receipt().is_none());
            return;
        }

        if matches!(admission_change, AdmissionChange::RemoveAfterHostAdmitted) {
            let (selected, advance) = pause_transport_at(key, Checkpoint::AdmissionResult);
            resume.send(()).unwrap();
            blocked.join().unwrap().unwrap();
            tokio::time::timeout(wait, selected)
                .await
                .expect("the real station accepted the attachment")
                .unwrap();
            assert_eq!(progress.load(Ordering::Acquire), 4);
            let commands = sessions.running[&key.session].commands.clone();
            sessions.close(key);
            advance.send(()).unwrap();
            tokio::time::timeout(wait, commands.closed())
                .await
                .expect("the closed station transport must retire");
            assert_eq!(progress.load(Ordering::Acquire), 4);
            assert!(sessions.next_receipt().is_none());
            return;
        }

        let media_checkpoint = match admission_change {
            AdmissionChange::RestartWithControl => Some(Checkpoint::ControlMessage),
            AdmissionChange::RestartWithRtp => Some(Checkpoint::RtpPacket),
            AdmissionChange::RestartWithSenderFeedback | AdmissionChange::InhibitWithSenderFeedback => {
                Some(Checkpoint::SenderFeedback)
            }
            _ => None,
        };
        if hold_radio_confirmation {
            // Legitimate trickle updates can fill the receipt queue while the
            // station graph is still awaiting confirmation.
            let capacity = sessions.running[&key.session].receipts.max_capacity();
            for sequence in 1..=capacity {
                let port = 50_000 + sequence;
                let candidate = format!("candidate:1 1 UDP 10 127.0.0.1 {port} typ host");
                assert!(sessions.candidate(CandidateWork {
                    key: CandidateKey { offer: key, sequence },
                    contents: Some(SecretBytes::new(candidate.into_bytes())),
                }).unwrap());
            }
        } else {
            sessions.candidate(CandidateWork {
                key: CandidateKey { offer: key, sequence: 1 },
                contents: None,
            }).unwrap();
        }
        let restart_attached = matches!(
            admission_change,
            AdmissionChange::ReattachTransceiver | AdmissionChange::ReattachWithoutRadioCallbacks
        );
        let replace_while_control = matches!(admission_change, AdmissionChange::ReplaceWhileControlSelected);
        let remove_while_control =
            matches!(admission_change, AdmissionChange::RemoveWhileControlSelected);
        let receive_only_request = replace_while_control
            || remove_while_control
            || matches!(admission_change, AdmissionChange::ReceiveOnlyTalkRequest);
        let first_endpoint = matches!(admission_change, AdmissionChange::RestartBeforeFirstEndpoint)
            .then(|| pause_transport_at(key, Checkpoint::TakeEndpoint));
        let pending_restart = if media_checkpoint.is_some()
            || restart_attached
            || receive_only_request
            || hold_radio_confirmation
            || first_endpoint.is_some()
        {
            // Select media on an ordinarily attached first generation.
            None
        } else {
            let next = WorkKey { ice_generation: 2, ..key };
            let (offer, pending) = browser.restart_offer().unwrap();
            sessions.restart(key, work(next, &offer), until).unwrap();
            Some((next, pending))
        };
        resume.send(()).unwrap();
        blocked.join().unwrap().unwrap();

        let next = if let Some((next, pending)) = pending_restart {
            let (answer, candidate) = pending_answer_candidate(&mut sessions, next);
            assert_eq!(candidate.addr(), address);
            browser.accept_restart_answer(pending, answer).unwrap();
            exchange_candidate(&mut sessions, &mut browser, next, candidate);
            next
        } else {
            key
        };
        if let Some((selected, resume)) = first_endpoint {
            let checkpoint = tokio::time::timeout(wait, selected).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            checkpoint.expect("transport selected its first live route").unwrap();
            assert_eq!(progress.load(Ordering::Acquire), 5);
            let running = &sessions.running[&key.session];
            let retired = Arc::clone(&running.media_closed);
            let observation = Arc::clone(&running.observation);
            assert_eq!(observation.lock().unwrap().graph_generation, 0);
            while let Some(receipt) = sessions.next_receipt() {
                assert!(matches!(receipt, Receipt::CandidateAccepted(candidate) if candidate.offer == key));
            }

            let (offer, pending) = browser.restart_offer().unwrap();
            let successor = WorkKey { ice_generation: 2, ..key };
            sessions.restart(key, work(successor, &offer), until).unwrap();
            assert!(retired.load(Ordering::Acquire));
            resume.send(()).unwrap();
            let (answer, candidate) = pending_answer_candidate(&mut sessions, successor);
            assert_eq!(candidate.addr(), address);
            browser.accept_restart_answer(pending, answer).unwrap();
            assert_eq!(sessions.renew(key, until), Err(Fault::Gone));
            exchange_candidate(&mut sessions, &mut browser, successor, candidate);
            wait_for_ready(&mut sessions, &mut browser, successor, binding, wait).await;
            {
                let view = observation.lock().unwrap();
                assert_eq!(view.connection_generation, successor.ice_generation);
                assert_ne!(view.graph_generation, 0);
            }
            sessions.close(successor);
            return;
        }
        if hold_radio_confirmation {
            // Let the real media owner take the endpoint and run a pacing turn
            // without the station's ordinary ticker publishing its receipt.
            let (entered, resume) = pause_transport_at(next, Checkpoint::PacedRoute);
            let selected = tokio::time::timeout(wait, entered).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            selected.expect("station offered the media route").unwrap();
            let (following, resume_following) = pause_transport_at(next, Checkpoint::PacedRoute);
            resume.send(()).unwrap();
            let selected = tokio::time::timeout(wait, following).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            selected
                .expect("unconfirmed graph must leave the transport running")
                .unwrap();
            assert_eq!(progress.load(Ordering::Acquire), 5);
            resume_following.send(()).unwrap();
            tokio::time::timeout(wait, async {
                let receipts = &sessions.running[&next.session].receipts;
                while receipts.len() < receipts.max_capacity() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }).await.expect("the native candidate acknowledgements fill the receipt queue");

            let (attempt, resume_attempt) = pause_transport_at(next, Checkpoint::PacedRoute);
            let clock = engine.clock();
            engine.run(move |host| {
                let owners = [(next.port, owner)].into();
                let before = host.live_domain(&owners, clock)?;
                assert!(!before.ports[&next.port].webrtc.contains_key(&binding));

                host.pump(clock)?;
                let confirmed = host.live_domain(&owners, clock)?;
                assert_ne!(confirmed.ports[&next.port].webrtc[&binding].graph_generation, 0);
                Ok(())
            }).unwrap();
            let selected = tokio::time::timeout(wait, attempt).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            selected.expect("selected a pacing turn on the confirmed graph").unwrap();
            let (retry, resume_retry) = pause_transport_at(next, Checkpoint::PacedRoute);
            resume_attempt.send(()).unwrap();
            let selected = tokio::time::timeout(wait, retry).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            selected.expect("a full receipt queue must leave the transport running").unwrap();
            assert_eq!(progress.load(Ordering::Acquire), 5);
            assert!(matches!(sessions.next_receipt(), Some(Receipt::CandidateAccepted(candidate)) if candidate.offer == next));
            resume_retry.send(()).unwrap();
            wait_for_ready(&mut sessions, &mut browser, next, binding, wait).await;
            sessions.close(next);
            return;
        }
        let control = wait_for_ready(&mut sessions, &mut browser, next, binding, wait).await;
        if receive_only_request {
            let (mut arrived, resume) = pause_transport_at(next, Checkpoint::ControlMessage);
            let check_event = |event| {
                assert!(!matches!(
                    event,
                    Event::ChannelData(_) | Event::Closed | Event::ChannelClose(_)
                ));
            };
            let talk = Control::RequestObservedTalk {
                ice_generation: webrtc::channel::Coordinate(next.ice_generation),
            }.encode().unwrap();
            assert!(browser.write_channel(ChannelKind::Control, false, &talk, 4096, 4096).unwrap());
            tokio::time::timeout(wait, async {
                loop {
                    tokio::select! {
                        received = &mut arrived => break received.unwrap(),
                        event = browser.next_event() => check_event(event.unwrap()),
                    }
                }
            }).await.expect("the controller received the request on a live channel");
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            if remove_while_control {
                let closed = Arc::clone(&sessions.running[&next.session].closed);
                sessions.close(next);
                assert!(closed.load(Ordering::Acquire));
                assert_eq!(sessions.renew(next, until), Err(Fault::Gone));
                assert!(sessions.next_receipt().is_none());
                resume.send(()).unwrap();
                return;
            }
            if replace_while_control {
                let closed = Arc::clone(&sessions.running[&next.session].closed);
                let permit = engine.media_admission(engine.fixture_revision());
                assert!(permit.current());
                adopt_renamed_station(&engine, revision, wait);
                assert!(!permit.current());
                assert!(!closed.load(Ordering::Acquire));
                assert_eq!(sessions.renew(next, until), Ok(()));
                resume.send(()).unwrap();
                tokio::time::timeout(wait, async {
                    loop {
                        if let Some(receipt) = sessions.next_receipt() {
                            assert!(matches!(receipt, Receipt::Closed(actual) if actual == next));
                            break;
                        }
                        tokio::select! {
                            event = browser.next_event() => assert!(!matches!(event.unwrap(), Event::ChannelData(_))),
                            _ = tokio::time::sleep(Duration::from_millis(2)) => {}
                        }
                    }
                })
                .await
                .expect("the active transport must retire after the station revision changes");
                assert_eq!(sessions.renew(next, until), Err(Fault::Gone));
                assert!(engine.modular_observed().status_ready);
                return;
            }
            resume.send(()).unwrap();
            let quiet = tokio::time::sleep(Duration::from_millis(200));
            tokio::pin!(quiet);
            loop {
                tokio::select! {
                    _ = &mut quiet => break,
                    event = browser.next_event() => check_event(event.unwrap()),
                }
            }
            let clock = engine.clock();
            engine.run(move |host| {
                let observed = host.live_domain(&[(next.port, owner)].into(), clock)?;
                let session = &observed.ports[&next.port].webrtc[&binding];
                assert!(!session.transceive && session.ingress.is_none());
                assert_ne!(session.graph_generation, 0);
                Ok(())
            }).unwrap();
            assert!(sessions.next_receipt().is_none());
            sessions.close(next);
            return;
        }
        if let Some(checkpoint) = media_checkpoint {
            let old_media_closed = Arc::clone(&sessions.running[&next.session].media_closed);
            assert!(!old_media_closed.load(Ordering::Acquire));
            let sender_feedback = checkpoint == Checkpoint::SenderFeedback;
            let resume = if sender_feedback {
                let selected = tokio::time::timeout(
                    wait,
                    observe_sender_rate(&mut browser, mid, &engine, next, owner, binding, true),
                )
                .await;
                drop(TRANSPORT_PAUSE.lock().unwrap().take());
                selected
                    .expect("the active transceiver selected a real sender report")
                    .unwrap()
            } else {
                let opus = checkpoint == Checkpoint::RtpPacket;
                let (mut held, resume) = pause_transport_at(next, checkpoint);
                let selected = tokio::time::timeout(wait, async {
                    queue_old_media(&mut browser, mid, next, opus).await;
                    loop {
                        tokio::select! {
                            result = &mut held => break result,
                            event = browser.next_event() => assert!(!matches!(
                                event.unwrap(), Event::ChannelData(_) | Event::Closed | Event::ChannelClose(_)
                            )),
                        }
                    }
                }).await;
                drop(TRANSPORT_PAUSE.lock().unwrap().take());
                selected.expect("the active transceiver selected the old media event").unwrap();
                resume
            };

            if matches!(admission_change, AdmissionChange::InhibitWithSenderFeedback) {
                let observation = Arc::clone(&sessions.running[&next.session].observation);
                let rate = observation.lock().unwrap().sender_rate;
                assert!(rate.is_some(), "the selected report belongs to an active sender");
                engine.inhibit_modular();
                assert!(!old_media_closed.load(Ordering::Acquire));
                resume.send(()).unwrap();
                require_station_transport_closed(&mut sessions, next, wait).await;
                assert_eq!(observation.lock().unwrap().sender_rate, rate);
                return;
            }

            let (offer, pending) = browser.restart_offer().unwrap();
            let successor = WorkKey { ice_generation: next.ice_generation + 1, ..next };
            sessions.restart(next, work(successor, &offer), until).unwrap();
            // Restart revokes the old graph while its selected event is still held.
            assert!(old_media_closed.load(Ordering::Acquire));
            assert_eq!(sessions.renew(next, until), Err(Fault::Gone));
            resume.send(()).unwrap();
            let (answer, candidate) = pending_answer_candidate(&mut sessions, successor);
            assert_eq!(candidate.addr(), address);
            if sender_feedback {
                // The actor resets its observation before publishing the restart answer.
                let observation = sessions.running[&successor.session].observation.lock().unwrap();
                assert_eq!(observation.connection_generation, successor.ice_generation);
                assert!(observation.sender_rate.is_none());
            }
            browser.accept_restart_answer(pending, answer).unwrap();
            exchange_candidate(&mut sessions, &mut browser, successor, candidate);
            sessions.candidate(CandidateWork {
                key: CandidateKey { offer: successor, sequence: 1 },
                contents: None,
            }).unwrap();
            confirm_restarted_media_fence(&mut sessions, &mut browser, successor, binding, control, wait).await;
            assert_eq!(sessions.renew(successor, until), Err(Fault::Gone));
            assert!(sessions.next_receipt().is_none());
            let clock = engine.clock();
            engine.run(move |host| {
                let station = host.live_domain(&[(successor.port, owner)].into(), clock)?;
                assert!(!station.ports[&successor.port].webrtc.contains_key(&binding));
                Ok(())
            }).unwrap();
            return;
        }
        if restart_attached {
            let (offer, pending) = browser.restart_offer().unwrap();
            let successor = WorkKey { ice_generation: next.ice_generation + 1, ..next };
            sessions.restart(next, work(successor, &offer), until).unwrap();
            let (answer, candidate) = pending_answer_candidate(&mut sessions, successor);
            assert_eq!(candidate.addr(), address);
            browser.accept_restart_answer(pending, answer).unwrap();
            exchange_candidate(&mut sessions, &mut browser, successor, candidate);
            sessions.candidate(CandidateWork {
                key: CandidateKey { offer: successor, sequence: 1 },
                contents: None,
            }).unwrap();
            if matches!(admission_change, AdmissionChange::ReattachWithoutRadioCallbacks) {
                // The fixture never adopts the first graph, so replacement returns Busy.
                tokio::time::timeout(Duration::from_secs(8), async {
                    loop {
                        match sessions.next_receipt() {
                            Some(Receipt::Closed(actual)) => {
                                assert_eq!(actual, successor);
                                break;
                            }
                            Some(Receipt::CandidateAccepted(candidate)) => assert_eq!(candidate.offer, successor),
                            Some(_) => panic!("a busy station must not acknowledge attachment"),
                            None => {}
                        }
                        tokio::select! {
                            event = browser.next_event() => {
                                assert!(!matches!(event.unwrap(), Event::ChannelData(_)));
                            }
                            _ = tokio::time::sleep(Duration::from_millis(2)) => {}
                        }
                    }
                }).await.expect("a failed station attachment must close before the setup deadline");
                assert_eq!(progress.load(Ordering::Acquire), 4);
                assert_eq!(sessions.renew(successor, until), Err(Fault::Gone));
                return;
            }
            assert_eq!(
                wait_for_ready(&mut sessions, &mut browser, successor, binding, wait).await,
                control
            );
            let clock = engine.clock();
            engine.run(move |host| {
                let observed = host.live_domain(&[(successor.port, owner)].into(), clock)?;
                let session = &observed.ports[&successor.port].webrtc[&binding];
                assert_eq!(session.connection_generation, successor.ice_generation);
                assert_ne!(session.graph_generation, 0);
                Ok(())
            }).unwrap();
            assert!(tokio::time::timeout(
                wait,
                observe_sender_rate(&mut browser, mid, &engine, successor, owner, binding, false),
            )
            .await
            .expect("the restarted transceiver must process fresh RTP and its sender reports")
            .is_none());
            sessions.close(successor);
            return;
        }
        if matches!(admission_change, AdmissionChange::ReplaceWhilePacing) {
            let permit = engine.media_admission(engine.fixture_revision());
            let (held, resume) = pause_transport_at(next, Checkpoint::PacedEndpoint);
            let selected = tokio::time::timeout(wait, held).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            selected.expect("the worker selected the admitted endpoint").unwrap();

            assert!(permit.current());
            adopt_renamed_station(&engine, revision, wait);
            assert!(!permit.current());
            assert!(Instant::now() < until);
            resume.send(()).unwrap();

            require_station_transport_closed(&mut sessions, next, wait).await;
            assert_eq!(sessions.renew(next, until), Err(Fault::Gone));
            assert!(engine.modular_observed().status_ready);
            return;
        }
        if matches!(admission_change, AdmissionChange::ExpireWhilePacing) {
            let (held, resume) = pause_transport_at(next, Checkpoint::PacedRoute);
            let selected = tokio::time::timeout(wait, held).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            selected.expect("the first pacing turn was selected").unwrap();

            let expires = Instant::now() + Duration::from_secs(1);
            sessions.renew(next, expires).unwrap();
            let (held, resume_next) = pause_transport_at(next, Checkpoint::PacedRoute);
            resume.send(()).unwrap();
            let selected = tokio::time::timeout(wait, held).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            selected.expect("the worker entered its next pacing turn").unwrap();
            // The next turn has applied the renewal and still owns the attached audio route.
            tokio::time::sleep_until(expires.into()).await;
            resume_next.send(()).unwrap();

            tokio::time::timeout(wait, async {
                loop {
                    if let Some(receipt) = sessions.next_receipt() {
                        assert!(matches!(receipt, Receipt::Closed(closed) if closed == next));
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("the held turn must stop at its authorization deadline");
            assert_eq!(sessions.renew(next, until), Err(Fault::Gone));
            assert!(engine.modular_observed().status_ready);
            return;
        }
        if matches!(
            admission_change,
            AdmissionChange::RestartWhilePacing | AdmissionChange::RemoveWhilePacing
        ) {
            let (held, resume) = pause_transport_at(next, Checkpoint::PacedRoute);
            let result = tokio::time::timeout(wait, held).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            result
                .expect("an attached route selected a pacing turn")
                .unwrap();
            if matches!(admission_change, AdmissionChange::RemoveWhilePacing) {
                sessions.close(next);
                assert_eq!(sessions.renew(next, until), Err(Fault::Gone));
                assert!(sessions.next_receipt().is_none());
                resume.send(()).unwrap();
                return;
            }
            let (offer, pending) = browser.restart_offer().unwrap();
            let successor = WorkKey {
                ice_generation: next.ice_generation + 1,
                ..next
            };
            // Clear any acknowledgements already completed before this pause.
            while let Some(receipt) = sessions.next_receipt() {
                assert!(matches!(receipt, Receipt::CandidateAccepted(candidate) if candidate.offer == next));
            }
            // A normal end-of-candidates update can already be queued for the current
            // generation when the next restart retires its route.
            sessions.candidate(CandidateWork {
                key: CandidateKey { offer: next, sequence: 1 },
                contents: None,
            }).unwrap();
            sessions
                .restart(next, work(successor, &offer), until)
                .unwrap();
            resume.send(()).unwrap();
            // The new answer must come first. The retired candidate cannot produce
            // an acknowledgement even though the actor reads it before the restart.
            let (answer, candidate) = pending_answer_candidate(&mut sessions, successor);
            browser.accept_restart_answer(pending, answer).unwrap();
            assert_eq!(candidate.addr(), address);
            assert_eq!(sessions.renew(next, until), Err(Fault::Gone));
            exchange_candidate(&mut sessions, &mut browser, successor, candidate);
            assert_eq!(
                wait_for_ready(&mut sessions, &mut browser, successor, binding, wait).await,
                control
            );

            // A slow media turn can fill the real command queue with a normal
            // burst of candidate updates. A refused end marker remains retryable.
            let (paused, release) = pause_transport_at(successor, Checkpoint::PacedRoute);
            let selected = tokio::time::timeout(wait, paused).await;
            drop(TRANSPORT_PAUSE.lock().unwrap().take());
            selected.expect("selected successor pacing turn").unwrap();
            let capacity = sessions.running[&successor.session].commands.capacity();
            assert!(capacity > 0);
            for sequence in 1..=capacity {
                let port = 50_000 + sequence;
                let candidate = format!("candidate:1 1 UDP 10 127.0.0.1 {port} typ host");
                assert!(sessions.candidate(CandidateWork {
                    key: CandidateKey { offer: successor, sequence },
                    contents: Some(SecretBytes::new(candidate.into_bytes())),
                }).unwrap());
            }
            let end = || CandidateWork {
                key: CandidateKey { offer: successor, sequence: capacity + 1 },
                contents: None,
            };
            assert!(!sessions.candidate(end()).unwrap());
            release.send(()).unwrap();

            tokio::time::timeout(wait, async {
                for expected in 1..=capacity {
                    loop {
                        if let Some(receipt) = sessions.next_receipt() {
                            let Receipt::CandidateAccepted(accepted) = receipt else {
                                panic!("candidate pressure must preserve the live transport");
                            };
                            assert_eq!(accepted.offer, successor);
                            if accepted.sequence != 0 {
                                assert_eq!(accepted.sequence, expected);
                                break;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                }
                assert!(sessions.candidate(end()).unwrap());
                loop {
                    if let Some(receipt) = sessions.next_receipt() {
                        assert!(matches!(receipt, Receipt::CandidateAccepted(accepted)
                            if accepted.offer == successor && accepted.sequence == capacity + 1));
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }).await.expect("candidate queue must drain and accept the exact retry");
            sessions.renew(successor, until).unwrap();
            sessions.close(successor);
            return;
        }
        if matches!(admission_change, AdmissionChange::ControlBudget) {
            verify_control_budget(&mut sessions, &mut browser, next, until).await;
            return;
        }
        if direction == Direction::Transceive {
            assert!(tokio::time::timeout(
                wait,
                observe_sender_rate(&mut browser, mid, &engine, next, owner, binding, false),
            )
            .await
            .expect("the admitted sender publishes a relative clock from two real RTCP reports")
            .is_none());
            sessions.close(next);
            return;
        }
        let receive_only_request = br#"{"type":"request_talk","ice_generation":"2"}"#;
        assert!(browser.write_channel(ChannelKind::Control, false, receive_only_request, 4096, 4096).unwrap());
        let observation = tokio::time::sleep(Duration::from_millis(80));
        tokio::pin!(observation);
        loop {
            tokio::select! {
                _ = &mut observation => break,
                event = browser.next_event() => match event.unwrap() {
                    Event::ChannelData(_) => panic!("receive-only route must announce Ready once and never grant talk"),
                    Event::ChannelClose(_) | Event::Closed => panic!("receive-only route should stay connected"),
                    _ => {}
                }
            }
        }
        assert!(sessions.next_receipt().is_none());
        let observed_generation = || {
            let clock = engine.clock();
            engine
                .run(move |host| {
                    let status = host.live_domain(&[(next.port, owner)].into(), clock)?;
                    Ok(status.ports[&next.port]
                        .webrtc
                        .get(&binding)
                        .map(|view| view.connection_generation))
                })
                .unwrap()
        };
        assert_eq!(observed_generation(), Some(next.ice_generation));

        // A suspended browser stops answering ICE connectivity checks without
        // sending a DTLS close or resetting either data channel. Keep its socket
        // bound and its authorization current while the owner's real timer runs.
        let until = Instant::now() + AUTHORIZATION_LIFETIME;
        sessions.renew(next, until).unwrap();
        let deadline = if matches!(admission_change, AdmissionChange::Inhibit | AdmissionChange::InhibitWhilePacing) {
            let (permit, inhibit) = engine.webrtc_admission(revision).unwrap();
            let resume = if matches!(admission_change, AdmissionChange::InhibitWhilePacing) {
                let (held, resume) = pause_transport_at(next, Checkpoint::PacedRoute);
                let result = tokio::time::timeout(wait, held).await;
                drop(TRANSPORT_PAUSE.lock().unwrap().take());
                result.expect("the attached route selected its pacing turn").unwrap();
                Some(resume)
            } else {
                None
            };
            // A configuration fault can inhibit media while session authorization is still valid.
            engine.inhibit_modular();
            assert!(permit.current());
            assert!(inhibit.load(Ordering::Acquire));
            if let Some(resume) = resume {
                resume.send(()).unwrap();
            }
            let inhibited = engine.modular_observed();
            assert!(!inhibited.status_ready);
            assert_eq!(inhibited.active_revision.as_deref(), Some(revision));
            assert_eq!(inhibited.owners.get(&next.port), Some(&owner));
            assert!(matches!(
                sessions.approve(
                    &principal,
                    next.port,
                    direction,
                    revision,
                    owner,
                    Instant::now(),
                ),
                Err(Fault::Unavailable)
            ));
            wait
        } else {
            Duration::from_secs(35)
        };
        tokio::time::timeout(deadline, async {
            loop {
                if let Some(receipt) = sessions.next_receipt() {
                    assert!(matches!(receipt, Receipt::Closed(closed) if closed == next));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the authorized station route must retire on inhibit or loss of ICE consent");
        assert_eq!(sessions.renew(next, until), Err(Fault::Gone));
        assert!(sessions.next_receipt().is_none());
        drop(browser);
        assert_eq!(observed_generation(), None);
    });
    assert_eq!(sessions.renew(key, until), Err(Fault::Gone));
    require_socket_released(address);
}

async fn verify_control_budget(
    sessions: &mut Sessions,
    browser: &mut UdpDriver,
    key: WorkKey,
    until: Instant,
) {
    use webrtc::channel::Coordinate;

    // No application data has arrived yet. The first message starts the next window.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let release = Control::ReleaseTalk {
        grant: Coordinate(1),
        epoch: Coordinate(1),
    }
    .encode()
    .unwrap();
    let request = Control::RequestObservedTalk {
        ice_generation: Coordinate(key.ice_generation),
    }
    .encode()
    .unwrap();
    let send = |browser: &mut UdpDriver, bytes: &[u8]| {
        assert!(
            browser
                .write_channel(ChannelKind::Control, false, bytes, 4096, 16_384)
                .unwrap()
        );
    };
    for _ in 1..DATA_MESSAGES_PER_SECOND[0] {
        // No talk grant exists yet, so these releases leave the route idle.
        send(browser, &release);
    }
    send(browser, &request);
    let boundary = Instant::now() + Duration::from_millis(800);
    tokio::time::timeout_at(boundary.into(), async {
        loop {
            match browser.next_event().await.unwrap() {
                Event::ChannelData(data) => {
                    assert_eq!(
                        Control::decode(&data.data),
                        Some(Control::TalkGranted {
                            grant: Coordinate(1),
                            epoch: Coordinate(1),
                        })
                    );
                    break;
                }
                Event::ChannelClose(_) | Event::Closed => panic!("the permitted burst closed"),
                _ => {}
            }
        }
    })
    .await
    .expect("the last permitted message must receive the real talk grant");
    assert!(sessions.next_receipt().is_none());
    assert!(sessions.renew(key, until).is_ok());

    send(browser, &release);
    tokio::time::timeout_at(boundary.into(), async {
        loop {
            if let Some(receipt) = sessions.next_receipt() {
                assert!(matches!(receipt, Receipt::Closed(closed) if closed == key));
                break;
            }
            tokio::select! {
                _ = browser.next_event() => {}
                _ = tokio::time::sleep(Duration::from_millis(2)) => {}
            }
        }
    })
    .await
    .expect("the next control message in the same window must retire the transport");
    assert_eq!(sessions.renew(key, until), Err(Fault::Gone));
    assert!(sessions.next_receipt().is_none());
}

async fn wait_for_ready(
    sessions: &mut Sessions,
    browser: &mut UdpDriver,
    key: WorkKey,
    binding: Id,
    wait: Duration,
) -> ChannelId {
    let running = &sessions.running[&key.session];
    let progress = Arc::clone(&running.progress);
    let server = || progress.load(Ordering::Acquire);
    let mut attached = false;
    let mut control = None;
    tokio::time::timeout(wait, async {
        while !attached || control.is_none() {
            match sessions.next_receipt() {
                Some(Receipt::CandidateAccepted(candidate)) => assert_eq!(candidate.offer, key),
                Some(Receipt::Attached(actual)) => {
                    assert_eq!(actual, key);
                    attached = true;
                }
                Some(_) => panic!("unexpected receipt while attaching generation {} (server {:?})", key.ice_generation, server()),
                None => {}
            }
            tokio::select! {
                event = browser.next_event() => match event.unwrap() {
                    Event::ChannelOpen(id, _) => assert!(browser.bind_channel(id, TIMING_LIFETIME_MS).is_some()),
                    Event::ChannelData(data) => {
                        assert_eq!(browser.bound_channel_kind(data.id), Some(ChannelKind::Control));
                        assert_eq!(Control::decode(&data.data), Some(Control::Ready {
                            binding: binding.to_string(),
                            ice_generation: webrtc::channel::Coordinate(key.ice_generation),
                        }));
                        control = Some(data.id);
                    }
                    Event::ChannelClose(_) | Event::Closed => panic!("setup must retain both channels"),
                    _ => {}
                },
                _ = tokio::time::sleep(Duration::from_millis(2)) => {}
            }
        }
    }).await.unwrap_or_else(|_| {
        let secure = browser.connection_state().secure_connected();
        let ready = control.is_some();
        panic!(
            "generation {} did not become Ready (attached={attached}, ready={ready}, browser_secure={secure}, server {:?})",
            key.ice_generation,
            server(),
        );
    });
    assert!(browser.connection_state().secure_connected());
    control.unwrap()
}

async fn confirm_restarted_media_fence(
    sessions: &mut Sessions,
    browser: &mut UdpDriver,
    key: WorkKey,
    binding: Id,
    control: ChannelId,
    wait: Duration,
) {
    let progress = Arc::clone(&sessions.running[&key.session].progress);
    let mut candidates = 0;
    let mut ready_seen = false;
    let mut quiet_until = None;
    let mut closing = false;
    tokio::time::timeout(wait, async {
        loop {
            match sessions.next_receipt() {
                Some(Receipt::CandidateAccepted(candidate)) => {
                    assert_eq!(candidate.offer, key);
                    assert_eq!(candidate.sequence, candidates);
                    candidates += 1;
                }
                Some(Receipt::Attached(actual)) => assert_eq!(actual, key),
                Some(Receipt::Closed(actual)) => {
                    assert!(closing, "restarted transport ended at stage {}", progress.load(Ordering::Acquire));
                    assert_eq!(actual, key);
                    break;
                }
                Some(_) => panic!("unexpected additional restart receipt"),
                None => {}
            }
            if !closing && candidates == 2 {
                if browser.connection_state().secure_connected() {
                    let now = Instant::now();
                    if now >= *quiet_until.get_or_insert(now + Duration::from_millis(250)) {
                        assert_eq!(browser.bound_channel_kind(control), Some(ChannelKind::Control));
                        // Close the retained real SCTP stream and require the owner to retire asynchronously.
                        browser.close_channel(control);
                        closing = true;
                    }
                } else {
                    quiet_until = None;
                }
            }
            tokio::select! {
                event = browser.next_event() => match event.unwrap() {
                    Event::ChannelData(data) => {
                        assert_eq!(data.id, control);
                        assert!(!ready_seen, "only the successor Ready is allowed");
                        assert_eq!(Control::decode(&data.data), Some(Control::Ready {
                            binding: binding.to_string(),
                            ice_generation: webrtc::channel::Coordinate(key.ice_generation),
                        }), "retired media cannot grant talk or report Opus");
                        ready_seen = true;
                    }
                    Event::ChannelClose(_) | Event::Closed => assert!(closing, "restart lost the association"),
                    _ => {}
                },
                _ = tokio::time::sleep(Duration::from_millis(2)) => {}
            }
        }
    }).await.unwrap_or_else(|_| {
        let stage = progress.load(Ordering::Acquire);
        let secure = browser.connection_state().secure_connected();
        panic!(
            "restart did not confirm media retirement (stage={stage}, secure={secure}, candidates={candidates}, closing={closing})",
        );
    });
}

async fn queue_old_media(browser: &mut UdpDriver, mid: Mid, key: WorkKey, opus: bool) {
    use webrtc::{RtpWrite, SeqNo, channel::Coordinate};

    let request = Control::RequestObservedTalk {
        ice_generation: Coordinate(key.ice_generation),
    }
    .encode()
    .unwrap();
    assert!(
        browser
            .write_channel(ChannelKind::Control, false, &request, 4096, 4096)
            .unwrap()
    );
    if !opus {
        return;
    }
    loop {
        match browser.next_event().await.unwrap() {
            Event::ChannelData(data) => {
                assert_eq!(
                    browser.bound_channel_kind(data.id),
                    Some(ChannelKind::Control)
                );
                assert!(matches!(
                    Control::decode(&data.data),
                    Some(Control::TalkGranted { grant, epoch }) if grant == epoch && grant.0 > 0
                ));
                break;
            }
            Event::Closed | Event::ChannelClose(_) => panic!("the attached transceiver closed"),
            _ => {}
        }
    }
    let provider = test_provider();
    let mut encoded = vec![0; provider.encoder_bytes()];
    let mut encoder = provider.encoder().unwrap();
    let frame = encoder.encode(&[0.1; FRAMES], &mut encoded, false).unwrap();
    assert_eq!(frame.packet_frames, PACKET_FRAMES);
    encoded.truncate(frame.encoded_bytes);
    let payload = browser.opus_payload(mid).unwrap();
    browser
        .write_rtp(
            mid,
            RtpWrite::new(
                payload,
                SeqNo::from(100_u64),
                96_000,
                Instant::now(),
                encoded,
            ),
        )
        .unwrap();
}

fn adopt_renamed_station(engine: &Arc<Engine>, previous: &str, timeout: Duration) {
    use crate::management::{
        Adoption, AdoptionOutcome, Confirmation, Runtime as _, native::NativeRuntime,
    };

    let changed = station::prepare(
        &[(LOCAL, "1000", json!({"name":"Renamed station"}))],
        &[(
            LOCAL,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    let runtime = NativeRuntime::new(Arc::clone(engine));
    let revision = "renamed-webrtc-station";
    assert_ne!(previous, revision);
    let mut prepared = runtime.prepare(&changed, revision).unwrap();
    runtime
        .prepare_credentials(&mut prepared, &Default::default())
        .unwrap();
    let confirmed = match runtime.adopt(prepared) {
        Adoption(Confirmation::Observed(outcome)) => outcome,
        Adoption(Confirmation::Pending(receipt)) => receipt.recv_timeout(timeout).unwrap(),
    };
    assert_eq!(confirmed, AdoptionOutcome::Confirmed);
    assert_eq!(
        runtime.observed().active_revision.as_deref(),
        Some(revision)
    );
}

async fn observe_sender_rate(
    browser: &mut UdpDriver,
    mid: Mid,
    engine: &Arc<Engine>,
    key: WorkKey,
    owner: u64,
    binding: Id,
    hold_next_report: bool,
) -> Option<tokio::sync::oneshot::Sender<()>> {
    use webrtc::{
        RtpWrite, SeqNo,
        channel::{Coordinate, Lease},
    };

    async fn control(browser: &mut UdpDriver) -> Control {
        loop {
            match browser.next_event().await.unwrap() {
                Event::ChannelOpen(id, _) => {
                    assert!(browser.bind_channel(id, TIMING_LIFETIME_MS).is_some());
                }
                Event::ChannelData(data) => return Control::decode(&data.data).unwrap(),
                Event::Closed | Event::ChannelClose(_) => panic!("the attached session closed"),
                _ => {}
            }
        }
    }

    let request = Control::RequestObservedTalk {
        ice_generation: Coordinate(key.ice_generation),
    }
    .encode()
    .unwrap();
    let request_talk = |browser: &mut UdpDriver| {
        assert!(
            browser
                .write_channel(ChannelKind::Control, false, &request, 4096, 4096)
                .unwrap()
        );
    };
    // The ordered channel delivers this binary request before the text request.
    // Only the text request selects observed talk and can publish ObservedRtp.
    let binary = Control::RequestTalk {
        ice_generation: Coordinate(key.ice_generation),
    }
    .encode()
    .unwrap();
    assert!(
        browser
            .write_channel(ChannelKind::Control, true, &binary, 4096, 4096)
            .unwrap()
    );
    request_talk(browser);
    let Control::TalkGranted { grant, epoch } = control(browser).await else {
        panic!("the admitted transceiver must receive a talk grant");
    };
    let provider = test_provider();
    let mut encoded = vec![0; provider.encoder_bytes()];
    let length = provider
        .encoder()
        .unwrap()
        .encode(&[0.1; FRAMES], &mut encoded, false)
        .unwrap()
        .encoded_bytes;
    encoded.truncate(length);
    let pt = browser.opus_payload(mid).unwrap();
    let origin = Instant::now();
    let packet = |index: u32| {
        RtpWrite::new(
            pt,
            SeqNo::from(100 + u64::from(index)),
            96_000 + index * PACKET_FRAMES,
            origin + Duration::from_millis(20 * u64::from(index)),
            encoded.clone(),
        )
    };
    let ssrc = browser.write_rtp(mid, packet(0)).unwrap();
    let Control::ObservedRtp { reference, .. } = control(browser).await else {
        panic!("the receiver must identify the first negotiated audio packet");
    };
    assert_eq!(reference.ssrc, *ssrc);
    let mut index = 0u32;
    let period = Duration::from_millis(20);
    let mut tick = tokio::time::interval_at((origin + period).into(), period);
    let sender_rate = || {
        let clock = engine.clock();
        engine
            .run(move |host| {
                let status = host.live_domain(&[(key.port, owner)].into(), clock)?;
                let connected = status.ports[&key.port].webrtc.get(&binding).unwrap();
                assert_eq!(connected.connection_generation, key.ice_generation);
                Ok(connected.sender_rate)
            })
            .unwrap()
    };
    let send_frame = |browser: &mut UdpDriver, index: u32| {
        let sample = reference.source_sample.0 + u64::from(index) * u64::from(PACKET_FRAMES);
        let lease = Lease {
            grant,
            epoch,
            sequence: Coordinate(u64::from(index)),
            start: Coordinate(sample),
            end: Coordinate(sample + 2 * u64::from(PACKET_FRAMES)),
        };
        assert!(
            browser
                .write_channel(
                    ChannelKind::Timing,
                    false,
                    &lease.encode().unwrap(),
                    4096,
                    4096
                )
                .unwrap()
        );
        assert_eq!(browser.write_rtp(mid, packet(index)).unwrap(), ssrc);
    };
    loop {
        tokio::select! {
            _ = tick.tick() => {
                index += 1;
                send_frame(browser, index);
                if let Some(rate) = sender_rate() {
                    assert_eq!(rate.ssrc, *ssrc);
                    assert!(rate.rtp_ticks.0 > 0 && rate.sender_elapsed_ns.0 > 0 && rate.receiver_elapsed_ns.0 > 0);
                    break;
                }
            }
            event = browser.next_event() => assert!(!matches!(event.unwrap(), Event::Closed | Event::ChannelClose(_))),
        }
    }

    if hold_next_report {
        let (mut held, resume) = pause_transport_at(key, Checkpoint::SenderFeedback);
        loop {
            tokio::select! {
                result = &mut held => {
                    result.unwrap();
                    return Some(resume);
                }
                _ = tick.tick() => {
                    index += 1;
                    send_frame(browser, index);
                }
                event = browser.next_event() => assert!(!matches!(
                    event.unwrap(), Event::Closed | Event::ChannelClose(_)
                )),
            }
        }
    }

    // Losing the timing refresh must retire the active source without closing
    // the authenticated control channel or waiting for a browser release.
    let quiet = tokio::time::sleep(Duration::from_millis(2 * u64::from(TIMING_LIFETIME_MS)));
    tokio::pin!(quiet);
    loop {
        tokio::select! {
            _ = &mut quiet => break,
            event = browser.next_event() => {
                assert!(!matches!(event.unwrap(), Event::Closed | Event::ChannelClose(_)));
            }
        }
    }
    assert!(sender_rate().is_none());
    request_talk(browser);
    let Control::TalkGranted {
        grant: next_grant,
        epoch: next_epoch,
    } = control(browser).await
    else {
        panic!("an expired talk lease must allow a fresh grant");
    };
    assert!(next_grant.0 > grant.0);
    assert_eq!(next_grant, next_epoch);
    None
}

pub(super) fn test_provider() -> OpusProvider {
    match std::env::var_os("RPTADV_TEST_WEBRTC_OPUS") {
        Some(path) => OpusProvider::load_from(Path::new(&path)),
        None => OpusProvider::load(),
    }
    .unwrap()
}

pub(super) fn test_playout(
    provider: &OpusProvider,
) -> (playout::Playout, Arc<Mutex<WebRtcObservation>>) {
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
    use crate::link::ring::{InboundPolicy, InboundRing};
    use rpt_advanced_core::{
        audio::{PcmRead, PcmStreamReader},
        controller::{
            ControllerSettings, CourtesySettings, NodeController, PlaybackDestination,
            PlaybackPolicy, PreparedMedia,
        },
        link::{AudioPeer, LinkAudio, PeerSignals, SourcePosition},
    };

    struct Notice;
    impl PcmStreamReader for Notice {
        fn render(&mut self, output: &mut [f32]) -> PcmRead {
            output.fill(0.5);
            PcmRead::FinalSamples(output.len())
        }
    }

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

    // The next source turn was queued before an outgoing phone call took isolation.
    let queued = AudioSpan {
        source_start: retired.source_start + FRAMES as u64,
        stream: clock.stream(),
        born_ns: Some(clock.now_ns()),
        ..retired
    };
    assert_eq!(source.write(queued, &[0.8; FRAMES]), 0);
    let call = endpoint.isolation.hold().unwrap();
    playout.send(&mut endpoint, &mut station, track).unwrap();
    assert!(endpoint.egress.peek_span().is_none());
    assert!(observation.lock().unwrap().anchor.is_none());

    // Use the station dispatcher to stamp the remaining blocks with their real epochs.
    let application =
        PeerSignals::for_webrtc("00000000-0000-4000-8000-000000000001".parse().unwrap());
    let (ingress, input) =
        InboundRing::redirected(48_000, InboundPolicy::Peer, &application.reply_target()).unwrap();
    let reply = ingress.signals().reply_target();
    reply.bind_media_isolation(Arc::clone(&endpoint.isolation));
    endpoint.ingress = ingress;
    let listener = AudioPeer::for_application(
        &reply,
        false,
        Arc::new(AtomicBool::new(true)),
        input,
        source,
        FRAMES,
    )
    .unwrap();
    let (graph, mut dispatcher) = LinkAudio::new(vec![listener], FRAMES).unwrap();
    let mut graph = graph.with_media_isolation(&mut dispatcher, Arc::clone(&endpoint.isolation));
    let (mut node, mut control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    node.process_audio(false, false, &[], &mut [0.; 12_000]);
    let notice = PreparedMedia::new_stream(Box::new(Notice))
        .unwrap()
        .with_playback_policy(PlaybackPolicy {
            destination: PlaybackDestination::Peers,
            ..Default::default()
        });
    assert!(control.queue_prepared_status(notice));
    let mut dispatch = |start, receiving| {
        let pos = SourcePosition {
            generation: queued.generation,
            stream: clock.stream(),
            sample: start,
            born_ns: Some(clock.now_ns()),
        };
        graph
            .process(&mut node, receiving, &mut [0.2; FRAMES], pos)
            .unwrap();
        assert_eq!(dispatcher.dispatch(1), 1);
    };
    let during = queued.source_start + FRAMES as u64;
    dispatch(during, false);
    let held = endpoint
        .egress
        .peek_span()
        .expect("the peer-directed notice reached the WebRTC queue");
    assert_eq!(held.isolation_epoch, endpoint.isolation.epoch());
    assert_eq!(held.isolation_epoch & 1, 1);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    assert!(endpoint.egress.peek_span().is_none());
    assert!(observation.lock().unwrap().anchor.is_none());

    drop(call);
    let mut next = during + FRAMES as u64;
    for checkpoint in [&BEFORE_OPUS_ENCODE, &BEFORE_RTP_HANDOFF] {
        dispatch(next, true);
        assert_eq!(
            endpoint.egress.peek_span().unwrap().isolation_epoch,
            endpoint.isolation.epoch()
        );

        // A new call can take isolation on either side of the Opus encode.
        let isolation = Arc::clone(&endpoint.isolation);
        let (publish, claim) = std::sync::mpsc::sync_channel(1);
        checkpoint.set(Some(Box::new(move || {
            assert!(publish.send(isolation.hold().unwrap()).is_ok());
        })));
        playout.send(&mut endpoint, &mut station, track).unwrap();
        let call = claim
            .try_recv()
            .expect("new call took isolation in playout");
        assert!(endpoint.admitted());
        assert_eq!(endpoint.isolation.epoch() & 1, 1);
        assert!(endpoint.egress.peek_span().is_none());
        {
            let status = observation.lock().unwrap();
            assert!(status.anchor.is_none());
            assert!(status.codec_input.is_none());
        }

        drop(call);
        next += FRAMES as u64;
    }
    dispatch(next, true);
    let resumed = endpoint.egress.peek_span().unwrap();
    assert_eq!(resumed.isolation_epoch, endpoint.isolation.epoch());
    let fresh = resumed.span;
    assert_eq!(fresh.source_start, next);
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
async fn playout_delivers_the_current_burst_anchor_after_the_control_queue_drains() {
    let (mut station, mut browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let provider = test_provider();
    let (mut playout, observation) = test_playout(&provider);
    let clock = Arc::new(SourceClock::new(Instant::now()));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(FRAMES, 2).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock.clone(), egress);
    let mut anchors = Vec::new();
    let mut bytes = 0;
    let mut cadence = tokio::time::interval(Duration::from_millis(20));

    // The station continues to produce new bursts while the browser is stalled.
    for burst in 1..=24 {
        cadence.tick().await;
        let span = AudioSpan {
            stream: clock.stream(),
            generation: 4,
            burst,
            source_start: 96_000 + (burst - 1) * FRAMES as u64,
            born_ns: Some(clock.now_ns()),
        };
        assert_eq!(source.write(span, &[0.1; FRAMES]), 0);
        playout.send(&mut endpoint, &mut station, track).unwrap();
        let reference = observation.lock().unwrap().anchor.clone().unwrap();
        assert_eq!(reference.source_sample.0, span.source_start);
        let anchor = Control::Anchor { reference };
        bytes += anchor.encode().unwrap().len();
        anchors.push(anchor);
    }
    let current = anchors.last().unwrap();
    assert!(bytes - current.encode().unwrap().len() > 4096);

    let mut delivered = Vec::new();
    let mut retry = tokio::time::interval(Duration::from_millis(5));
    tokio::time::timeout(Duration::from_secs(5), async {
        while delivered.last() != Some(current) {
            tokio::select! {
                event = station.next_event() => { event.unwrap(); }
                event = browser.next_event() => match event.unwrap() {
                    Event::ChannelData(data) => delivered.push(Control::decode(&data.data).unwrap()),
                    Event::Closed | Event::ChannelClose(_) => panic!("the established session closed"),
                    _ => {}
                },
                _ = retry.tick() => playout.send(&mut endpoint, &mut station, track).unwrap(),
            }
        }
    }).await.expect("resume delivery of the current burst anchor");

    // Already queued anchors retain their order. The pending update follows the latest burst.
    assert!(delivered.len() > 1 && delivered.len() < anchors.len());
    let (latest, prefix) = delivered.split_last().unwrap();
    assert_eq!(prefix, &anchors[..prefix.len()]);
    assert_eq!(latest, current);
}

#[tokio::test]
async fn ready_retries_when_the_reliable_control_channel_is_full() {
    let (mut station, mut browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let (mut playout, observation) = test_playout(&test_provider());
    let clock = Arc::new(SourceClock::new(Instant::now()));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(FRAMES, 2).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(Arc::clone(&clock), egress);
    let span = AudioSpan {
        stream: clock.stream(),
        generation: 4,
        burst: 1,
        source_start: 96_000,
        born_ns: Some(clock.now_ns()),
    };
    assert_eq!(source.write(span, &[0.1; FRAMES]), 0);
    playout.send(&mut endpoint, &mut station, track).unwrap();
    let reference = observation.lock().unwrap().anchor.clone().unwrap();
    let binding = reference.binding.parse().unwrap();
    let bytes = Control::Anchor { reference }.encode().unwrap();
    for _ in 0..32 {
        if !station
            .write_channel(
                ChannelKind::Control,
                false,
                &bytes,
                4096,
                4096 + bytes.len(),
            )
            .unwrap()
        {
            break;
        }
    }

    let key = WorkKey {
        session: "00000000-0000-4000-8000-000000000053".parse().unwrap(),
        port: LOCAL.parse().unwrap(),
        ice_generation: 2,
    };
    let frame = ready(binding, key).unwrap();
    let expected = Control::decode(&frame).unwrap();
    let (outbox, mut receipts) = mpsc::channel(1);
    assert_eq!(publish_ready(&mut station, &outbox, key, &frame), Ok(false));
    assert!(matches!(
        receipts.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    let mut queued = false;
    let mut cadence = tokio::time::interval(Duration::from_millis(5));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::select! {
                event = station.next_event() => { event.unwrap(); }
                event = browser.next_event() => match event.unwrap() {
                    Event::ChannelData(data) if Control::decode(&data.data) == Some(expected.clone()) => {
                        assert!(queued);
                        break;
                    }
                    Event::Closed | Event::ChannelClose(_) => panic!("Ready must retry on the same association"),
                    _ => {}
                },
                _ = cadence.tick(), if !queued => {
                    queued = publish_ready(&mut station, &outbox, key, &frame).unwrap();
                }
            }
        }
    }).await.expect("Ready follows the already-queued controls");
    assert!(matches!(receipts.try_recv(), Ok(Receipt::Attached(actual)) if actual == key));
    assert!(matches!(
        receipts.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    drop(receipts);
    assert_eq!(publish_ready(&mut station, &outbox, key, &frame), Err(()));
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
async fn playout_meter_waits_for_current_graph_and_source_samples() {
    let (mut station, _browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let provider = test_provider();
    let (mut playout, observation) = test_playout(&provider);
    let clock = Arc::new(SourceClock::new(Instant::now()));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(FRAMES, 1).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(Arc::clone(&clock), egress);
    let mut cursor = 96_000;
    let mut previous_epoch = None;

    // Switch the graph first, then the clock's source while keeping that graph.
    for (run, generation) in [4, 5, 5].into_iter().enumerate() {
        if run == 2 {
            clock.restart();
        }
        let start = cursor;
        observation.lock().unwrap().graph_generation = generation;
        for packet in 0..3 {
            let span = AudioSpan {
                generation,
                burst: 1,
                source_start: cursor,
                stream: clock.stream(),
                born_ns: Some(clock.now_ns()),
            };
            assert_eq!(source.write(span, &[0.2; FRAMES]), 0);
            playout.send(&mut endpoint, &mut station, track).unwrap();
            cursor += FRAMES as u64;
            let observed = observation.lock().unwrap();
            if packet == 0 {
                assert!(observed.anchor.is_some());
                assert!(observed.codec_input.is_none());
            }
        }
        let reading = observation.lock().unwrap().codec_input.unwrap();
        assert_eq!(reading.graph_generation, generation);
        assert_eq!(reading.source_generation, clock.stream());
        assert_eq!(reading.end_sample, start + 2_400);
        if let Some(epoch) = previous_epoch {
            assert!(reading.measurement_epoch > epoch);
        }
        previous_epoch = Some(reading.measurement_epoch);
    }
}

#[tokio::test]
async fn playout_holds_the_previous_meter_until_opus_carries_the_new_window() {
    let (mut station, _browser, mid) = connected_audio().await;
    let track = (mid, station.opus_payload(mid).unwrap());
    let (mut playout, observation) = test_playout(&test_provider());
    let clock = Arc::new(SourceClock::new(Instant::now() - Duration::from_secs(1)));
    clock.restart();
    let (mut source, egress) = LinkAudioQueue::new(FRAMES, 1).unwrap().into_endpoints();
    let mut endpoint = Endpoint::for_playout_test(clock.clone(), egress);
    let start = 96_000;
    let born = clock.now_ns() - 120_000_000;

    // Each step supplies 20 ms. At 100 ms of PCM the second 50 ms meter window
    // is complete, but the Opus lookahead still holds part of it.
    let expected_ends = [
        None,
        None,
        Some(2_400),
        Some(2_400),
        Some(2_400),
        Some(4_800),
    ];
    for (packet, end) in expected_ends.into_iter().enumerate() {
        let packet = packet as u64;
        let span = AudioSpan {
            stream: clock.stream(),
            generation: 4,
            burst: 1,
            source_start: start + packet * FRAMES as u64,
            born_ns: Some(born + packet * 20_000_000),
        };
        assert_eq!(source.write(span, &[0.2; FRAMES]), 0);
        playout.send(&mut endpoint, &mut station, track).unwrap();
        let status = observation.lock().unwrap();
        assert_eq!(status.anchor.as_ref().unwrap().source_sample.0, start);
        assert_eq!(
            status.codec_input.map(|reading| reading.end_sample),
            end.map(|offset| start + offset),
            "packet {packet}"
        );
    }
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

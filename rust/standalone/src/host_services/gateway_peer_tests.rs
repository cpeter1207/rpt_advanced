use super::*;
use gateway_pcm::{Event, PcmGrant};
use std::{
    os::{fd::AsFd, unix::net::UnixStream},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use uuid::Uuid;

#[derive(Default)]
struct Captured {
    events: Vec<(u32, usize)>,
    pcm: Vec<f32>,
    text: Vec<Vec<u8>>,
}
unsafe extern "C" fn receive(context: *mut c_void, event: u32, data: *const c_void, count: usize) {
    let captured = unsafe { &mut *context.cast::<Captured>() };
    captured.events.push((event, count));
    if event == 1 {
        captured
            .text
            .push(unsafe { std::slice::from_raw_parts(data.cast::<u8>(), count) }.to_vec());
    }
    if event == 3 {
        captured
            .pcm
            .extend_from_slice(unsafe { std::slice::from_raw_parts(data.cast(), count) });
    }
}
unsafe extern "C" fn count_step(context: *mut c_void) -> i32 {
    unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
    0
}

#[test]
fn scheduled_bridge_uses_native_receipts_and_joins_before_releasing_product_context() {
    let sdk = crate::gateway_pcm_test_sdk();
    let origin = sdk.now_ns();
    let (station, provider) = UnixStream::pair().unwrap();
    let grant = PcmGrant {
        station: [1; 16],
        worker: [2; 16],
        endpoint: [3; 16],
        generation: 1,
        downlink: 0,
        uplink: 0,
        expires: origin + 10_000_000_000,
        rate: 8000,
    };
    let offer = sdk.offer(station.as_fd(), &grant).unwrap();
    let (mut provider, mut ingress) = sdk.accept_offer(provider.as_fd(), &grant).unwrap();
    let (mut owner, audio) = offer.confirm().unwrap();
    let mut events = provider.open_events().unwrap();
    let mut downlink = provider.open_scheduled_receive().unwrap();
    let scheduled = owner.open_scheduled_send().unwrap();
    let (mut text_owner, text) = gateway_text::Owner::pair();
    let media = Media {
        audio,
        scheduled,
        text,
        events: owner.open_events().unwrap(),
        origin_ns: origin,
        rate: 8000,
        codec: "ulaw".into(),
        endpoint: Uuid::from_bytes(grant.endpoint),
    };
    let (stop, mut closed) = oneshot::channel();
    let mut peer = Handle::new(sdk.clone(), media, "716701".into(), "716799".into(), stop).unwrap();
    assert_eq!(
        (&*peer.local, &*peer.remote, &*peer.codec, peer.rate),
        ("716701", "716799", "ulaw", 8000)
    );
    assert!(peer.live());
    assert_eq!(peer.send_text(b"!NEWKEY1!"), 0);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        type Pipe = rptadv_station_ipc::Channel<8192>;
        let (host, worker) = tokio::net::UnixStream::pair().unwrap();
        let cred = host.peer_cred().unwrap();
        let (host,worker) = tokio::join!(Pipe::connect(host,cred.uid(),cred.pid()),Pipe::negotiate(worker,cred.uid()));
        let (mut host,mut worker)=(host.unwrap(),worker.unwrap());
        let grant = serde_json::json!({"test":"exact-product-owned-text"});
        let endpoint=Uuid::from_bytes([3;16]);
        let timestamp = sdk.now_ns();
        let station = text_owner.turn(&mut host,&grant,endpoint,1,timestamp);
        let provider = async {
            let request=worker.receive().await.unwrap();
            assert_eq!(request["op"]["text"]["send"]["bytes_b64"],"IU5FV0tFWTEh");
            assert_eq!(request["op"]["text"]["receive"],true);
            worker.send(&serde_json::json!({"grant":grant,"endpoint":endpoint,"sequence":1,"state":"text","sent":{"token":1,"accepted":true},"received":{"token":3,"expires":timestamp+100_000_000,"offset":0,"length":9,"bytes_b64":"IUlBWEtFWSF/"}})).await.unwrap();
        };
        tokio::join!(station,provider).0.unwrap();
    });
    let mut initial = Captured::default();
    assert_eq!(
        unsafe { peer.read(receive, ptr::from_mut(&mut initial).cast()) },
        0
    );
    assert_eq!(initial.events, [(1, 9)]);
    assert_eq!(initial.text, [b"!IAXKEY!".to_vec()]);
    let mut output = [0; 8];
    let mut result = unsafe { std::mem::zeroed() };
    assert_eq!(
        peer.prepare(&[0.5; 80], &mut output[..2], 0, &mut result),
        2
    );
    assert_eq!(result.consumed_frames, 0);
    assert_eq!(peer.prepare(&[0.5; 80], &mut output, 0, &mut result), 1);
    assert_eq!(peer.prepare(&[0.5; 80], &mut output, 0, &mut result), 0);
    assert_eq!((result.packet_frames, result.source_frames), (160, 160));
    let timestamp = peer.elapsed();
    assert_eq!(peer.send(&output, 160, timestamp), Ok(false));
    assert_eq!(peer.send(&output, 160, timestamp.wrapping_add(1)), Err(()));
    let now = sdk.now_ns();
    owner.turn(now).unwrap();
    provider.turn(now).unwrap();
    let (token, payload) = downlink.receive(now).unwrap().unwrap();
    assert_eq!(
        (payload.position, payload.timestamp_ms, payload.reset),
        (0, timestamp, true)
    );
    assert_eq!(payload.samples, &[0.5; 160]);
    peer.observe_event(Event {
        kind: EventKind::Audio(true),
        token: token.get() + 1,
        expires: payload.expires,
    });
    assert!(peer.pending.as_ref().unwrap().receipt.is_none());
    assert!(
        events
            .send(
                now,
                Event {
                    kind: EventKind::Audio(true),
                    token: token.get(),
                    expires: payload.expires
                }
            )
            .unwrap()
    );
    assert!(
        events
            .send(
                now,
                Event {
                    kind: EventKind::RemoteKey(true),
                    token: 19,
                    expires: now + 1_000_000_000
                }
            )
            .unwrap()
    );
    assert!(ingress.publish(now, 3, now + 1_000_000_000, &[-0.25]));
    provider.turn(now).unwrap();
    owner.turn(now).unwrap();
    assert_eq!(peer.send(&output, 160, timestamp), Ok(true));
    let mut received = Captured::default();
    let ctx = ptr::from_mut(&mut received).cast();
    for _ in 0..8 {
        let tick = sdk.now_ns();
        provider.turn(tick).unwrap();
        owner.turn(tick).unwrap();
        assert_eq!(unsafe { peer.read(receive, ctx) }, 0);
    }
    assert_eq!(received.events, [(4, 0), (6, 3), (3, 1)]);
    assert_eq!(received.pcm, [-0.25]);

    // Drain the accepted packet before acknowledging its finite end.
    let end_stamp = timestamp.wrapping_add(20);
    assert_eq!(peer.send(&[], 0, end_stamp), Ok(false));
    assert_eq!(peer.send(&[], 0, end_stamp), Ok(false));
    assert_eq!(peer.prepare(&[0.25], &mut output, 0, &mut result), -1);
    let tick = sdk.now_ns();
    owner.turn(tick).unwrap();
    provider.turn(tick).unwrap();
    let (end_token, end) = downlink.receive(tick).unwrap().unwrap();
    assert_eq!((end.position, end.timestamp_ms), (160, end_stamp));
    assert!(end.samples.is_empty());
    assert!(
        events
            .send(
                tick,
                Event {
                    kind: EventKind::Audio(true),
                    token: end_token.get(),
                    expires: end.expires,
                }
            )
            .unwrap()
    );
    provider.turn(tick).unwrap();
    owner.turn(tick).unwrap();
    assert_eq!(peer.send(&[], 0, end_stamp), Ok(true));
    assert!(peer.pending.is_none());
    assert_eq!(peer.reset(), 0);
    assert_eq!(peer.send_digit(b'X'), -1);
    assert_eq!(peer.send_digit(b'7'), 0);
    assert_eq!(peer.send_digit(b'8'), -1);
    let tick = sdk.now_ns();
    owner.turn(tick).unwrap();
    provider.turn(tick).unwrap();
    let digit = events.receive(tick).unwrap().unwrap();
    assert_eq!((digit.kind, digit.token), (EventKind::Digit(b'7'), 1));
    peer.observe_event(Event {
        kind: EventKind::DigitReceipt(true),
        token: digit.token + 1,
        expires: digit.expires,
    });
    assert_eq!(peer.pending_digit, Some((digit.token, digit.expires)));
    assert!(
        events
            .send(
                tick,
                Event {
                    kind: EventKind::DigitReceipt(true),
                    ..digit
                }
            )
            .unwrap()
    );
    provider.turn(tick).unwrap();
    owner.turn(tick).unwrap();
    assert_eq!(peer.send_digit(b'8'), 0);

    let counter = AtomicUsize::new(0);
    let clock = Arc::clone(&peer.clock);
    let registration =
        unsafe { clock.attach(count_step, ptr::from_ref(&counter).cast_mut().cast()) }.unwrap();
    clock.set_deadline(0);
    registration.wake();
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while counter.load(Ordering::Relaxed) == 0 {
        assert!(std::time::Instant::now() < until);
        std::thread::yield_now();
    }
    registration.stop();
    drop(registration);
    let count = counter.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(4));
    assert_eq!(counter.load(Ordering::Relaxed), count);
    drop(peer);
    assert!(matches!(
        closed.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
}

#[test]
fn gateway_flush_requires_a_matching_packet_and_positive_native_receipt() {
    let sdk = crate::gateway_pcm_test_sdk();
    for (rate, cancelled) in [(0, false), (8000, true), (8000, false)] {
        let origin = sdk.now_ns();
        let (station, provider) = UnixStream::pair().unwrap();
        let grant = PcmGrant {
            station: [1; 16],
            worker: [2; 16],
            endpoint: [3; 16],
            generation: 1,
            downlink: 0,
            uplink: 0,
            expires: origin + 10_000_000_000,
            rate: 8000,
        };
        let offer = sdk.offer(station.as_fd(), &grant).unwrap();
        let (mut provider, _ingress) = sdk.accept_offer(provider.as_fd(), &grant).unwrap();
        let (mut owner, audio) = offer.confirm().unwrap();
        let mut events = provider.open_events().unwrap();
        let mut downlink = provider.open_scheduled_receive().unwrap();
        let (_text_owner, text) = gateway_text::Owner::pair();
        let media = Media {
            audio,
            scheduled: owner.open_scheduled_send().unwrap(),
            text,
            events: owner.open_events().unwrap(),
            origin_ns: origin,
            rate,
            codec: "ulaw".into(),
            endpoint: Uuid::from_bytes(grant.endpoint),
        };
        let (stop, mut closed) = oneshot::channel();
        if cancelled {
            closed.close();
        }
        let candidate = Handle::new(sdk.clone(), media, "716701".into(), "716799".into(), stop);
        if rate == 0 || cancelled {
            assert!(candidate.is_none());
            continue;
        }
        let mut peer = candidate.unwrap();
        let now = sdk.now_ns();
        peer.event = Some((now, Notice::Digit(b'3')));
        peer.poll(now).unwrap();
        assert!(peer.event.is_none());
        let token = peer.digit_token;
        peer.digit_token = u64::MAX;
        assert_eq!(peer.send_digit(b'3'), -1);
        assert!(peer.pending_digit.is_none());
        peer.digit_token = token;
        let mut output = [0; COOKIE];
        // The result and ingress output are plain zero-initialized C value records.
        let mut result = unsafe { std::mem::zeroed() };
        let mut snapshot = unsafe { std::mem::zeroed() };
        assert_eq!(peer.radio_owner_snapshot(&mut snapshot), 0);
        assert_eq!(peer.send_text(b""), -1);
        assert_eq!(peer.send(&[], 0, 0), Err(()));
        assert_eq!(peer.send(&output, 160, 0), Err(()));
        assert_eq!(peer.prepare(&[], &mut output, 2, &mut result), -1);
        assert_eq!(peer.prepare(&[f32::NAN], &mut output, 0, &mut result), -1);
        assert_eq!(peer.prepare(&[], &mut output, 1, &mut result), 0);
        assert_eq!(result.encoded_bytes, 0);
        assert_eq!(peer.prepare(&[0.25], &mut output, 1, &mut result), 0);
        assert_eq!((result.packet_frames, result.source_frames), (160, 1));
        assert_eq!(peer.prepare(&[], &mut output, 1, &mut result), -1);
        let stamp = peer.elapsed();
        assert_eq!(peer.send(&[], 1, stamp), Err(()));
        assert_eq!(peer.send(&output, 1, stamp), Err(()));
        assert_eq!(peer.send(&output[..1], 160, stamp), Err(()));
        assert_eq!(peer.send(&output, 160, stamp), Ok(false));
        let now = sdk.now_ns();
        owner.turn(now).unwrap();
        provider.turn(now).unwrap();
        let (token, span) = downlink.receive(now).unwrap().unwrap();
        assert_eq!(span.samples.len(), 160);
        assert_eq!(span.samples[0], 0.25);
        assert_eq!(span.samples[1..], [0.; 159]);
        let rejected = Event {
            kind: EventKind::Audio(false),
            token: token.get(),
            expires: span.expires,
        };
        assert!(events.send(now, rejected).unwrap());
        provider.turn(now).unwrap();
        owner.turn(now).unwrap();
        assert_eq!(peer.send(&output, 160, stamp), Err(()));
        assert_eq!(peer.send(&[], 0, stamp), Err(()));
        assert_eq!(peer.reset(), 0);

        let mut received = Captured::default();
        let ctx = ptr::from_mut(&mut received).cast();
        let now = sdk.now_ns();
        for (token, kind) in [
            (1, EventKind::Digit(b'3')),
            (2, EventKind::RemoteKey(false)),
        ] {
            let event = Event {
                kind,
                token,
                expires: now + 1_000_000_000,
            };
            assert!(events.send(now, event).unwrap());
        }
        provider.turn(now).unwrap();
        owner.turn(now).unwrap();
        peer.poll(now).unwrap();
        peer.poll(now).unwrap();
        // The valid callback context remains live across each synchronous read.
        assert_eq!(unsafe { peer.read(receive, ctx) }, 0);
        assert_eq!(received.events, [(2, 1)]);
        assert_eq!(unsafe { peer.read(receive, ctx) }, 0);
        assert_eq!(received.events, [(2, 1), (5, 0)]);

        closed.close();
        assert!(!peer.live());
        assert_eq!(peer.send_digit(b'4'), -1);
        assert_eq!(peer.send_text(b"advisory"), -1);
        assert_eq!(peer.prepare(&[], &mut output, 0, &mut result), -1);
        assert_eq!(peer.send(&output, 160, stamp), Err(()));
        assert_eq!(
            peer.radio_owner_snapshot(&mut snapshot),
            abi::RPTADV_PEER_REMOTE_HANGUP
        );
        assert_eq!(
            unsafe { peer.read(receive, ctx) },
            abi::RPTADV_PEER_REMOTE_HANGUP
        );
        assert_eq!(received.events, [(2, 1), (5, 0)]);
    }
}

#[test]
fn an_unacknowledged_pcm_packet_expires_without_being_reported_as_sent() {
    let sdk = crate::gateway_pcm_test_sdk();
    let origin = sdk.now_ns();
    let (station, provider) = UnixStream::pair().unwrap();
    let grant = PcmGrant {
        station: [1; 16],
        worker: [2; 16],
        endpoint: [3; 16],
        generation: 1,
        downlink: 0,
        uplink: 0,
        expires: origin + 10_000_000_000,
        rate: 8000,
    };
    let offer = sdk.offer(station.as_fd(), &grant).unwrap();
    let (mut provider, _ingress) = sdk.accept_offer(provider.as_fd(), &grant).unwrap();
    let (mut owner, audio) = offer.confirm().unwrap();
    let mut downlink = provider.open_scheduled_receive().unwrap();
    let (_text_owner, text) = gateway_text::Owner::pair();
    let media = Media {
        audio,
        scheduled: owner.open_scheduled_send().unwrap(),
        text,
        events: owner.open_events().unwrap(),
        origin_ns: origin,
        rate: 8000,
        codec: "ulaw".into(),
        endpoint: Uuid::from_bytes(grant.endpoint),
    };
    let (stop, _closed) = oneshot::channel();
    let mut peer = Handle::new(sdk.clone(), media, "716701".into(), "716799".into(), stop).unwrap();
    let mut output = [0; COOKIE];
    // The codec result is a plain C value record.
    let mut result = unsafe { std::mem::zeroed() };
    assert_eq!(peer.prepare(&[0.25; 160], &mut output, 0, &mut result), 0);
    let stamp = peer.elapsed();
    assert_eq!(peer.send(&output, 160, stamp), Ok(false));
    let now = sdk.now_ns();
    owner.turn(now).unwrap();
    provider.turn(now).unwrap();
    let (_token, span) = downlink.receive(now).unwrap().unwrap();
    assert_eq!(span.samples, &[0.25; 160]);
    // The native provider received the packet but has not completed it.
    let expires = span.expires;
    assert!(peer.pending.as_ref().unwrap().receipt.is_none());
    let remaining = expires.saturating_sub(sdk.now_ns());
    std::thread::sleep(Duration::from_nanos(remaining) + Duration::from_millis(5));
    assert!(peer.live());
    assert_eq!(peer.send(&output, 160, stamp), Err(()));
    assert_eq!(peer.reset(), 0);
}

/// Ordinary local PCM peers, with both native queue owners kept alive.
struct QueueFixture {
    sdk: Sdk,
    owner: gateway_pcm::Pump,
    provider: gateway_pcm::Pump,
    _ingress: Audio,
    events: Events,
    downlink: gateway_pcm::ScheduledReceive,
    peer: Handle,
    _text_owner: gateway_text::Owner,
    _closed: oneshot::Receiver<()>,
}

impl QueueFixture {
    fn new() -> Self {
        let sdk = crate::gateway_pcm_test_sdk();
        let origin = sdk.now_ns();
        let (station, provider) = UnixStream::pair().unwrap();
        let grant = PcmGrant {
            station: [1; 16],
            worker: [2; 16],
            endpoint: [3; 16],
            generation: 1,
            downlink: 0,
            uplink: 0,
            expires: origin + 10_000_000_000,
            rate: 8000,
        };
        let offer = sdk.offer(station.as_fd(), &grant).unwrap();
        let (mut provider, ingress) = sdk.accept_offer(provider.as_fd(), &grant).unwrap();
        let (mut owner, audio) = offer.confirm().unwrap();
        let events = provider.open_events().unwrap();
        let downlink = provider.open_scheduled_receive().unwrap();
        let (text_owner, text) = gateway_text::Owner::pair();
        let media = Media {
            audio,
            scheduled: owner.open_scheduled_send().unwrap(),
            text,
            events: owner.open_events().unwrap(),
            origin_ns: origin,
            rate: 8000,
            codec: "ulaw".into(),
            endpoint: Uuid::from_bytes(grant.endpoint),
        };
        let (stop, closed) = oneshot::channel();
        let peer = Handle::new(sdk.clone(), media, "716701".into(), "716799".into(), stop).unwrap();
        Self {
            sdk,
            owner,
            provider,
            _ingress: ingress,
            events,
            downlink,
            peer,
            _text_owner: text_owner,
            _closed: closed,
        }
    }

    fn wait_past(&self, expires: u64) {
        let remaining = expires.saturating_sub(self.sdk.now_ns());
        std::thread::sleep(Duration::from_nanos(remaining) + Duration::from_millis(5));
    }

    fn pump_downlink(&mut self) -> u64 {
        let tick = self.sdk.now_ns();
        self.owner.turn(tick).unwrap();
        self.provider.turn(tick).unwrap();
        tick
    }
}

#[test]
fn digit_backpressure_preserves_the_next_token_until_native_queue_drains() {
    let mut f = QueueFixture::new();

    // The native event queue has two credits. Leave its real pump stopped
    // while each outstanding digit ages out at the actual 200 ms deadline.
    for (token, digit) in [(1, b'1'), (2, b'2')] {
        assert_eq!(f.peer.send_digit(digit), 0);
        let (actual, expires) = f.peer.pending_digit.unwrap();
        assert_eq!(actual, token);
        f.wait_past(expires);
    }
    assert!(f.peer.live());
    assert_eq!(f.peer.send_digit(b'3'), -1);
    assert_eq!(f.peer.digit_token, 2);

    let tick = f.pump_downlink();
    assert!(f.events.receive(tick).unwrap().is_none());
    assert_eq!(f.peer.send_digit(b'3'), 0);
    let tick = f.pump_downlink();
    let event = f.events.receive(tick).unwrap().unwrap();
    assert_eq!((event.token, event.kind), (3, EventKind::Digit(b'3')));
    assert!(
        f.events
            .send(
                tick,
                Event {
                    kind: EventKind::DigitReceipt(true),
                    ..event
                }
            )
            .unwrap()
    );
    f.provider.turn(tick).unwrap();
    f.owner.turn(tick).unwrap();
    assert_eq!(f.peer.send_digit(b'4'), 0);
}

#[test]
fn scheduled_queue_backpressure_retries_the_same_prepared_packet_after_drain() {
    let mut f = QueueFixture::new();
    let mut bytes = [0; COOKIE];
    // The encode result is a plain C value record.
    let mut encoded = unsafe { std::mem::zeroed() };

    // The first two spans represent cancelled local codec epochs whose
    // already submitted native packets have not yet reached the provider.
    for sample in [0.125, 0.25] {
        assert_eq!(
            f.peer.prepare(&[sample; 160], &mut bytes, 0, &mut encoded),
            0
        );
        let stamp = f.peer.elapsed();
        assert_eq!(f.peer.send(&bytes, 160, stamp), Ok(false));
        assert!(f.peer.pending.is_some());
        assert_eq!(f.peer.reset(), 0);
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(f.peer.prepare(&[-0.5; 160], &mut bytes, 0, &mut encoded), 0);
    let stamp = f.peer.elapsed();
    assert_eq!(f.peer.send(&bytes, 160, stamp), Ok(false));
    assert!(f.peer.pending.is_none(), "no native credit was consumed");
    assert!(f.peer.prepared);

    let tick = f.pump_downlink();
    for (token, value) in [(1, 0.125), (2, 0.25)] {
        let (actual, span) = f.downlink.receive(tick).unwrap().unwrap();
        assert_eq!(actual.get(), token);
        assert_eq!(span.samples, &[value; 160]);
        assert!(span.reset);
    }
    assert!(f.downlink.receive(tick).unwrap().is_none());
    assert_eq!(f.peer.send(&bytes, 160, stamp), Ok(false));
    let tick = f.pump_downlink();
    let (token, span) = f.downlink.receive(tick).unwrap().unwrap();
    assert_eq!(token.get(), 3);
    assert_eq!(span.timestamp_ms, stamp);
    assert_eq!(span.samples, &[-0.5; 160]);
    assert!(
        f.events
            .send(
                tick,
                Event {
                    kind: EventKind::Audio(true),
                    token: token.get(),
                    expires: span.expires,
                }
            )
            .unwrap()
    );
    f.provider.turn(tick).unwrap();
    f.owner.turn(tick).unwrap();
    assert_eq!(f.peer.send(&bytes, 160, stamp), Ok(true));
    assert!(!f.peer.prepared);
}

#[test]
fn a_prepared_pcm_packet_that_waits_too_long_is_rejected_before_native_admission() {
    let mut f = QueueFixture::new();
    let mut bytes = [0; COOKIE];
    // The encode result is a plain C value record.
    let mut encoded = unsafe { std::mem::zeroed() };
    assert_eq!(f.peer.prepare(&[0.25; 160], &mut bytes, 0, &mut encoded), 0);
    let stamp = f.peer.elapsed();
    let deadline = birth(f.peer.origin, f.sdk.now_ns(), stamp) + AGE;
    f.wait_past(deadline);
    assert!(f.peer.live());
    assert_eq!(f.peer.send(&bytes, 160, stamp), Err(()));
    assert!(f.peer.pending.is_none());
    let tick = f.pump_downlink();
    assert!(f.downlink.receive(tick).unwrap().is_none());
    assert_eq!(f.peer.reset(), 0);
    assert_eq!(
        f.peer.prepare(&[-0.25; 160], &mut bytes, 0, &mut encoded),
        0
    );
    let stamp = f.peer.elapsed();
    assert_eq!(f.peer.send(&bytes, 160, stamp), Ok(false));
    let tick = f.pump_downlink();
    let (token, span) = f.downlink.receive(tick).unwrap().unwrap();
    assert_eq!(token.get(), 1);
    assert_eq!(span.samples, &[-0.25; 160]);
}

#[test]
fn dropping_native_pcm_pump_rejects_peer_construction_with_open_stop_receiver() {
    let sdk = crate::gateway_pcm_test_sdk();
    let origin = sdk.now_ns();
    let (station, provider) = UnixStream::pair().unwrap();
    let grant = PcmGrant {
        station: [1; 16],
        worker: [2; 16],
        endpoint: [3; 16],
        generation: 1,
        downlink: 0,
        uplink: 0,
        expires: origin + 10_000_000_000,
        rate: 8000,
    };
    let offer = sdk.offer(station.as_fd(), &grant).unwrap();
    let (_provider, _ingress) = sdk.accept_offer(provider.as_fd(), &grant).unwrap();
    let (mut owner, audio) = offer.confirm().unwrap();
    let (_text_owner, text) = gateway_text::Owner::pair();
    let media = Media {
        audio,
        scheduled: owner.open_scheduled_send().unwrap(),
        text,
        events: owner.open_events().unwrap(),
        origin_ns: origin,
        rate: 8000,
        codec: "ulaw".into(),
        endpoint: Uuid::from_bytes(grant.endpoint),
    };
    let (stop, mut closed) = oneshot::channel();
    assert!(media.audio.active(sdk.now_ns()));
    assert!(!stop.is_closed());

    // The local native owner goes away before Product attaches the peer.
    drop(owner);
    assert!(!media.audio.active(sdk.now_ns()));
    assert!(!stop.is_closed());
    assert!(Handle::new(sdk, media, "716701".into(), "716799".into(), stop).is_none());
    assert!(matches!(
        closed.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
}

#[test]
fn dropping_live_native_pcm_pump_fences_queued_audio_with_open_stop_receiver() {
    let mut f = QueueFixture::new();
    let mut output = [0; COOKIE];
    // The encode result is a plain C value record.
    let mut encoded = unsafe { std::mem::zeroed() };
    let mut captured = Captured::default();
    let context = ptr::from_mut(&mut captured).cast();
    assert_eq!(
        f.peer.prepare(&[0.25; 160], &mut output, 0, &mut encoded),
        0
    );
    let stamp = f.peer.elapsed();
    assert_eq!(f.peer.send(&output, 160, stamp), Ok(false));
    assert!(f.peer.pending.is_some());

    let tick = f.sdk.now_ns();
    assert!(f._ingress.publish(tick, 0, tick + AGE, &[-0.25; 160]));
    f.provider.turn(tick).unwrap();
    f.owner.turn(tick).unwrap();
    assert!(f.peer.live());

    // Local native shutdown revokes the attachment even before the separate
    // lease supervisor closes its Product stop receiver.
    drop(f.owner);
    assert!(!f.peer.stop.is_closed());
    assert!(!f.peer.audio.active(f.sdk.now_ns()));
    assert!(!f.peer.live());
    assert_eq!(
        unsafe { f.peer.read(receive, context) },
        abi::RPTADV_PEER_REMOTE_HANGUP
    );
    assert!(captured.events.is_empty());
    assert!(captured.pcm.is_empty());
    assert_eq!(f.peer.send(&output, 160, stamp), Err(()));
    assert!(!f.peer.stop.is_closed());
}

#[tokio::test]
async fn radio_snapshot_reports_only_pcm_delivered_by_the_current_owner() {
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    let sdk = crate::gateway_pcm_test_sdk();
    let origin = sdk.now_ns();
    let (station, provider) = UnixStream::pair().unwrap();
    let grant = PcmGrant {
        station: [1; 16],
        worker: [2; 16],
        endpoint: [3; 16],
        generation: 1,
        downlink: 0,
        uplink: 0,
        expires: origin + 3_000_000_000,
        rate: 8000,
    };
    let offer = sdk.offer(station.as_fd(), &grant).unwrap();
    let (mut provider, mut ingress) = sdk.accept_offer(provider.as_fd(), &grant).unwrap();
    let (mut owner, audio) = offer.confirm().unwrap();
    let (station, worker) = tokio::net::UnixStream::pair().unwrap();
    let credentials = station.peer_cred().unwrap();
    let (station, worker) = tokio::join!(
        gateway_text::Child::connect(station, credentials.uid(), credentials.pid()),
        gateway_text::Child::negotiate(worker, credentials.uid())
    );
    let (transport, text) = gateway_text::Transport::attached_radio(station.unwrap());
    let mut worker = worker.unwrap();
    let endpoint = Uuid::from_bytes(grant.endpoint);
    let proof = json!({"test":"radio-owner-snapshot"});
    let retiring = AtomicBool::new(false);
    let born = sdk.now_ns();
    let exchange = transport.run(&sdk, &proof, endpoint, 1, || {
        retiring.load(Ordering::Acquire)
    });
    let reply =
        async {
            let request = worker.receive().await.unwrap();
            assert_eq!(request["grant"], proof);
            assert_eq!(request["op"]["text"]["endpoint"], json!(endpoint));
            worker.send(&json!({
            "grant":proof,"endpoint":endpoint,"sequence":1,"state":"text",
            "radio_ingress":{"explicit_unkey_serial":0,"key_unkey_serial":0,
                "tagged_through":160,"voice":{"position":160,"born_ns":born,"unkey_serial":0}}
        })).await.unwrap();
            retiring.store(true, Ordering::Release);
        };
    tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(exchange, reply).0.unwrap();
    })
    .await
    .unwrap();
    let media = Media {
        audio,
        scheduled: owner.open_scheduled_send().unwrap(),
        text,
        events: owner.open_events().unwrap(),
        origin_ns: origin,
        rate: 8000,
        codec: "ulaw".into(),
        endpoint,
    };
    let (stop, _closed) = oneshot::channel();
    let mut peer = Handle::new(sdk.clone(), media, "716701".into(), "716799".into(), stop).unwrap();
    let mut snapshot = unsafe { std::mem::zeroed() };
    assert_eq!(peer.radio_owner_snapshot(&mut snapshot), 1);
    assert_eq!(snapshot.pcm_frames, 0);
    assert_eq!(snapshot.tagged_through, 160);

    let now = sdk.now_ns();
    let expires = now + 200_000_000;
    assert!(
        ingress
            .publish_received(now, 0, expires, born, &[0.25; 160])
            .unwrap()
    );
    let mut captured = Captured::default();
    let ctx = ptr::from_mut(&mut captured).cast();
    tokio::time::timeout(Duration::from_secs(1), async {
        while captured.pcm.is_empty() {
            let tick = sdk.now_ns();
            provider.turn(tick).unwrap();
            owner.turn(tick).unwrap();
            assert_eq!(unsafe { peer.read(receive, ctx) }, 0);
            if captured.pcm.is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(captured.pcm, [0.25; 160]);
    assert_eq!(peer.radio_owner_snapshot(&mut snapshot), 1);
    assert_eq!(
        (
            snapshot.pcm_position,
            snapshot.pcm_frames,
            snapshot.pcm_born_ns,
            snapshot.pcm_expires
        ),
        (0, 160, born, expires)
    );
    assert_eq!(unsafe { peer.read(receive, ctx) }, 0);
    assert_eq!(peer.radio_owner_snapshot(&mut snapshot), 1);
    assert_eq!(snapshot.pcm_frames, 0);
}

#[tokio::test]
async fn native_provider_contract_gateway_rejects_fifo_errors_and_missing_timing() {
    for mode in [1, 2, 4] {
        let sdk = crate::fault_gateway_pcm_sdk(mode);
        let origin = sdk.now_ns();
        let (station, provider) = UnixStream::pair().unwrap();
        let grant = PcmGrant {
            station: [1; 16],
            worker: [2; 16],
            endpoint: [3; 16],
            generation: 1,
            downlink: 0,
            uplink: 0,
            expires: origin + 3_000_000_000,
            rate: 8000,
        };
        let offer = sdk.offer(station.as_fd(), &grant).unwrap();
        let (_remote, _ingress) = sdk.accept_offer(provider.as_fd(), &grant).unwrap();
        let (mut owner, audio) = offer.confirm().unwrap();
        let (text_station, text_worker) = tokio::net::UnixStream::pair().unwrap();
        let creds = text_station.peer_cred().unwrap();
        let (text_station, _worker) = tokio::join!(
            gateway_text::Child::connect(text_station, creds.uid(), creds.pid()),
            gateway_text::Child::negotiate(text_worker, creds.uid())
        );
        let (_radio, text) = gateway_text::Transport::attached_radio(text_station.unwrap());
        let (_text_owner, plain_text) = gateway_text::Owner::pair();
        let media = Media {
            audio,
            scheduled: owner.open_scheduled_send().unwrap(),
            text: if mode == 4 { text } else { plain_text },
            events: owner.open_events().unwrap(),
            origin_ns: origin,
            rate: 8000,
            codec: "ulaw".into(),
            endpoint: Uuid::from_bytes(grant.endpoint),
        };
        let (stop, mut closed) = oneshot::channel();
        let peer = Handle::new(sdk.clone(), media, "716701".into(), "716799".into(), stop);
        if mode == 4 {
            assert!(sdk.require_timed_pcm().is_err());
            assert!(peer.is_none());
            assert!(matches!(
                closed.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ));
        } else {
            let mut peer = peer.unwrap();
            assert!(peer.live());
            if mode == 1 {
                assert_eq!(peer.send_digit(b'1'), -1);
            }
            let mut captured = Captured::default();
            assert_eq!(
                unsafe { peer.read(receive, ptr::from_mut(&mut captured).cast()) },
                -1
            );
            assert!(captured.events.is_empty() && captured.pcm.is_empty());
        }
    }
    eprintln!("ACTUAL_NATIVE_GATEWAY_CONTRACT_FAILURES_REFUSED");
}

#[test]
fn expired_gap_successor_resumes_at_live_pcm_once_without_replaying_silence() {
    let mut f = QueueFixture::new();
    let mut captured = Captured::default();
    let context = ptr::from_mut(&mut captured).cast();
    let now = f.sdk.now_ns();
    assert!(f._ingress.publish(now, 160, now + AGE, &[0.75; 160]));
    f.provider.turn(now).unwrap();
    f.owner.turn(now).unwrap();
    assert_eq!(unsafe { f.peer.read(receive, context) }, 0);
    assert_eq!(captured.events, [(6, 160)]);

    // Model a full ring that could not finish admitting the gap before
    // its successor expired. An empty poll must preserve recovery.
    let expiry = f.sdk.now_ns();
    f.peer.queued.as_mut().unwrap().source.expires = expiry;
    assert_eq!(unsafe { f.peer.read(receive, context) }, 0);
    assert_eq!(captured.events, [(6, 160)]);
    assert!(f.peer.last_radio_pcm().is_none());

    let now = f.sdk.now_ns();
    assert!(f._ingress.publish(now, 3200, now + AGE, &[0.25; 160]));
    f.provider.turn(now).unwrap();
    f.owner.turn(now).unwrap();
    assert_eq!(unsafe { f.peer.read(receive, context) }, 0);
    assert_eq!(captured.events, [(6, 160), (3, 160)]);
    assert_eq!(captured.pcm, [0.25; 160]);
    assert_eq!(f.peer.next, 3360);

    // The next ordinary packet loss still has its exact source duration.
    let now = f.sdk.now_ns();
    assert!(f._ingress.publish(now, 3520, now + AGE, &[-0.25; 160]));
    f.provider.turn(now).unwrap();
    f.owner.turn(now).unwrap();
    assert_eq!(unsafe { f.peer.read(receive, context) }, 0);
    assert_eq!(unsafe { f.peer.read(receive, context) }, 0);
    assert_eq!(captured.events, [(6, 160), (3, 160), (6, 160), (3, 160)]);
    assert_eq!(captured.pcm[160..], [-0.25; 160]);
}

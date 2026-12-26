use super::*;
use crate::gateway_pcm::tests::{account, pair, turn};
use rptadv_gateway_pcm_sdk::{Pump, Span};

fn attached(
    protocol: Protocol,
    admission: Option<Arc<Admission>>,
) -> (Box<Call>, Worker, Pump, Audio) {
    let (mut local, input, remote, output) = pair();
    let call = PrivateCall::gateway(
        &account(1, protocol),
        1,
        "127.0.0.1:5060".parse().unwrap(),
        input,
        &mut local,
        0,
        admission,
    )
    .unwrap();
    match call.0 {
        Transport::Gateway(call) => (call, local, remote, output),
        #[cfg(feature = "native-fixtures")]
        _ => unreachable!(),
    }
}

#[test]
fn only_confirmed_admission_allows_the_flushed_packet_and_its_exact_retry() {
    let admission = Arc::new(Admission::default());
    let (call, mut local, mut remote, mut output) =
        attached(Protocol::Sip, Some(Arc::clone(&admission)));
    let mut events = remote.open_events().unwrap();
    let mut bytes = [0; PACKET * 4];
    // SAFETY: the result contains only integers and prepare initializes all fields.
    let mut result = unsafe { std::mem::zeroed() };
    assert_eq!(
        call.prepare(&[], &mut [], 2, &mut result),
        Err(Error::Input)
    );
    assert_eq!(call.prepare(&[], &mut [], 1, &mut result), Ok(2));
    assert_eq!(call.prepare(&[0.5], &mut [], 0, &mut result), Ok(2));
    assert_eq!(call.prepare(&[0.5], &mut bytes, 1, &mut result), Ok(0));
    assert_eq!((result.source_frames, result.packet_frames), (1, 160));
    assert_eq!(&bytes[..4], &0.5f32.to_ne_bytes());
    assert!(bytes[4..].iter().all(|&byte| byte == 0));
    admission.accept().unwrap();
    assert!(!call.established());
    let deadline = call.elapsed() + 200;
    assert_eq!(call.send_digit(b'3'), Ok(1));
    assert_eq!(call.send(&bytes, 160, 20, deadline), Ok(1));
    turn(&mut local, &mut remote);
    assert!(output.receive(now_ns()).unwrap().is_none());
    assert!(events.receive(now_ns()).unwrap().is_none());

    admission.confirm();
    assert!(call.established());
    assert_eq!(call.send(&bytes, 160, 20, deadline), Ok(1));
    assert_eq!(call.send(&bytes, 160, 21, deadline), Err(Error::Input));
    assert_eq!(call.send(&bytes, 160, 20, deadline + 1), Err(Error::Input));
    assert_eq!(call.send(&[0; 640], 160, 20, deadline), Err(Error::Input));
    assert_eq!(call.send(&bytes, 160, 20, deadline), Ok(1));
    turn(&mut local, &mut remote);
    let block = output.receive(now_ns()).unwrap().unwrap();
    assert_eq!((block.position(), block.samples()[0]), (160, 0.5));
    let receipt = Event {
        kind: Kind::Audio(false),
        token: block.position(),
        expires: block.expires(),
    };
    assert!(output.receive(now_ns()).unwrap().is_none());
    assert!(events.send(now_ns(), receipt).unwrap());
    turn(&mut local, &mut remote);
    assert_eq!(call.send(&bytes, 160, 20, deadline), Ok(2));
}

#[test]
fn keypad_retries_use_one_symbol_and_require_the_exact_receipt() {
    let (call, mut local, mut remote, _output) = attached(Protocol::Sip, None);
    let mut events = remote.open_events().unwrap();
    assert_eq!(call.send_digit(b'?'), Err(Error::Input));
    for (digit, accepted) in [(b'3', false), (b'#', true)] {
        assert_eq!(call.send_digit(digit), Ok(1));
        assert_eq!(call.send_digit(b'9'), Err(Error::Input));
        assert_eq!(call.send_digit(digit), Ok(1));
        turn(&mut local, &mut remote);
        let mut sent = events.receive(now_ns()).unwrap().unwrap();
        assert_eq!(sent.kind, Kind::Digit(digit));
        assert!(events.receive(now_ns()).unwrap().is_none());
        sent.kind = Kind::DigitReceipt(accepted);
        assert!(events.send(now_ns(), sent).unwrap());
        turn(&mut local, &mut remote);
        assert_eq!(call.send_digit(digit), Ok(if accepted { 0 } else { -1 }));
    }
}

#[test]
fn deadline_and_owner_loss_retire_pending_media_without_republication() {
    let (call, local, _remote, _output) = attached(Protocol::Sip, None);
    let bytes = [0; 640];
    let send = |timestamp, deadline| call.send(&bytes, 160, timestamp, deadline);
    // The last unacknowledged units reached their original deadline before repoll.
    {
        let mut m = call.media().unwrap();
        m.sent = Some(InFlight {
            token: 0,
            data: bytes,
            expires: call.start,
            receipt: None,
        });
        m.dialed = Some(InFlight {
            token: 1,
            data: b'1',
            expires: call.start,
            receipt: None,
        });
        m.sequence = 1;
    }
    assert_eq!(send(0, 0), Ok(2));
    assert_eq!(call.send_digit(b'1'), Ok(-1));
    let deadline = call.elapsed() + 200;
    assert_eq!(send(20, deadline), Ok(1));
    assert_eq!(call.send_digit(b'2'), Ok(1));
    drop(local);
    assert!(!call.live());
    assert_eq!(send(20, deadline), Ok(2));
    assert_eq!(call.send_digit(b'2'), Ok(-1));
    assert_eq!(call.send_digit(b'3'), Ok(-1));
}

// These callbacks are synchronous. The fixture owns the context until read returns.
#[derive(Default)]
struct Capture {
    response: i32,
    symbols: Vec<u32>,
    resets: usize,
    samples: Vec<f32>,
    overcredit: bool,
}

unsafe extern "C" fn digit(ctx: *mut c_void, symbol: u32) -> i32 {
    let capture = unsafe { &mut *ctx.cast::<Capture>() };
    capture.symbols.push(symbol);
    capture.response
}

unsafe extern "C" fn reset(ctx: *mut c_void) -> i32 {
    let capture = unsafe { &mut *ctx.cast::<Capture>() };
    capture.resets += 1;
    capture.response
}

unsafe extern "C" fn audio(
    ctx: *mut c_void,
    _: u64,
    pcm: *const f32,
    count: usize,
    _: u32,
    _: *const abi::rptadv_source_birth_v1,
) -> usize {
    let capture = unsafe { &mut *ctx.cast::<Capture>() };
    if capture.overcredit {
        return count + 1;
    }
    capture
        .samples
        .extend_from_slice(unsafe { std::slice::from_raw_parts(pcm, count) });
    count
}

fn read(call: &Call, capture: &mut Capture) -> Result<u32, Error> {
    let sink = abi::rptadv_peer_source_sink_v1 {
        struct_size: size_of::<abi::rptadv_peer_source_sink_v1>() as u32,
        abi_version: 1,
        host_clock_epoch: 1,
        context: std::ptr::from_mut(capture).cast(),
        audio_timed: Some(audio),
        digit: Some(digit),
        source_discontinuity: Some(reset),
        // SAFETY: all omitted optional ABI callbacks are null.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: initialized sink and writable result remain live through this call.
    let mut result = unsafe { std::mem::zeroed() };
    unsafe { call.read(0, &sink, &mut result) }?;
    Ok(result.progress)
}

#[test]
fn invalid_completion_and_sink_headers_cannot_consume_a_digit() {
    let (call, mut local, mut remote, _output) = attached(Protocol::Sip, None);
    let mut events = remote.open_events().unwrap();
    let now = now_ns();
    let expires = now + AGE;
    let mut publish = |kinds: [Kind; 2]| {
        for (token, kind) in kinds.into_iter().enumerate() {
            let event = Event {
                kind,
                token: token as u64 + 1,
                expires,
            };
            assert!(events.send(now, event).unwrap());
        }
        turn(&mut local, &mut remote);
    };
    let mut capture = Capture::default();
    publish([Kind::Audio(false), Kind::DigitReceipt(false)]);
    assert_eq!(read(&call, &mut capture), Ok(0));
    publish([Kind::RemoteKey(true), Kind::Digit(b'8')]);
    let progress = crate::progress::Progress::default();
    let mut sink = progress.sink(8000, now);
    // SAFETY: sink and result are full live objects, including during size rejection.
    let mut result = unsafe { std::mem::zeroed() };
    let mut reject = |completion, sink: &abi::rptadv_peer_source_sink_v1| {
        assert_eq!(
            unsafe { call.read(completion, sink, &mut result) },
            Err(Error::Input)
        );
    };
    reject(1, &sink);
    sink.struct_size -= 1;
    reject(0, &sink);
    sink.struct_size += 1;
    sink.abi_version = 2;
    reject(0, &sink);
    sink.abi_version = 1;
    sink.host_clock_epoch = 0;
    reject(0, &sink);

    capture.response = 1;
    assert_eq!(read(&call, &mut capture), Ok(2));
    capture.response = -1;
    assert_eq!(read(&call, &mut capture), Err(Error::Input));
    assert_eq!(capture.symbols, [u32::from(b'8'); 2]);
    call.media().unwrap().poll(expires).unwrap();
    capture.response = 0;
    assert_eq!(read(&call, &mut capture), Ok(0));
    assert_eq!(capture.symbols.len(), 2);
}

#[test]
fn iax_source_keeps_reset_and_samples_until_credit_and_detects_a_missing_token() {
    let (call, mut local, mut remote, _output) = attached(Protocol::Iax2, None);
    let mut sender = remote.open_scheduled_send().unwrap();
    let mut capture = Capture::default();
    assert_eq!(read(&call, &mut capture), Ok(0));
    let mut submit = |position, reset, samples: &[f32]| {
        let now = now_ns();
        let span = Span {
            position,
            expires: now + AGE,
            timestamp_ms: 100 + position as u32,
            reset,
            samples,
        };
        sender.submit(now, span).unwrap().unwrap();
        turn(&mut local, &mut remote);
    };

    submit(0, false, &[0.25]);
    assert_eq!(read(&call, &mut capture), Ok(1));
    assert_eq!(capture.resets, 0);
    submit(1, true, &[0.5]);
    capture.response = 1;
    assert_eq!(read(&call, &mut capture), Ok(2));
    capture.response = -1;
    assert_eq!(read(&call, &mut capture), Err(Error::Input));
    assert_eq!(capture.samples, [0.25]);
    capture.response = 0;
    capture.overcredit = true;
    assert_eq!(read(&call, &mut capture), Err(Error::Input));
    capture.overcredit = false;
    assert_eq!(read(&call, &mut capture), Ok(1));
    assert_eq!(capture.resets, 3);
    assert_eq!(capture.samples, [0.25, 0.5]);

    // A valid transport end marker is not an audio unit. The subsequent
    // span skips its token and must deliver the lost source discontinuity.
    submit(2, false, &[]);
    assert_eq!(read(&call, &mut capture), Err(Error::Input));
    submit(2, false, &[-0.5]);
    assert_eq!(read(&call, &mut capture), Ok(1));
    assert_eq!(capture.resets, 4);
    assert_eq!(capture.samples, [0.25, 0.5, -0.5]);
    assert_eq!(read(&call, &mut capture), Ok(0));
}

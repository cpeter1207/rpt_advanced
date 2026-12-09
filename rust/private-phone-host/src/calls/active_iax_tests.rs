//! Exercise one real IAX registrar, provider-owned executor and connected G.711 Echo leg.
use super::{
    PrivateCall, Transport, abi,
    source_capture::{self, Audio},
    test_provider,
};
use crate::{
    Error,
    phone::{AccountRow, PreparedAccount, Protocol},
    selection::{DialAttempt, NativePaths, PhoneHost},
};
use std::{
    ffi::c_void,
    io::{BufRead, BufReader},
    mem::size_of,
    net::SocketAddr,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

struct Pbx(Child);
impl Drop for Pbx {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}
struct Turn {
    audio: Audio,
    next: Instant,
    encoded: [u8; 160],
    pending: Option<(usize, u32, u32)>,
    digit: Option<u8>,
    latest: Option<(u32, u32, u64, u64, u64, SocketAddr)>,
    receiving_hangup: bool,
    error: bool,
}
struct Echo {
    call: PrivateCall,
    turn: Mutex<Turn>,
}
impl Echo {
    fn step(&self) -> Result<(), Error> {
        let mut turn = self.turn.lock().unwrap();
        let Turn {
            audio,
            next,
            encoded,
            pending,
            digit,
            latest,
            receiving_hangup,
            ..
        } = &mut *turn;
        if *receiving_hangup {
            if audio.state == 3 {
                return Ok(());
            }
            return match source_capture::read(&self.call, audio) {
                Err(Error::Provider) if audio.state == 3 => Ok(()),
                result => result,
            };
        }
        if let Some(symbol) = digit.take()
            && self.call.send_digit(symbol)? != 0
        {
            return Err(Error::Provider);
        }
        if pending.is_none() && Instant::now() >= *next {
            let pcm: [f32; 160] = std::array::from_fn(|i| if i % 32 < 16 { 0.25 } else { -0.25 });
            let mut result: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
            result.struct_size = size_of::<abi::rptadv_codec_encode_result_v1>() as u32;
            if self.call.prepare(&pcm, encoded, 0, &mut result)? != 0
                || result.consumed_frames != 160
                || result.packet_frames != 160
                || result.encoded_bytes != 160
            {
                return Err(Error::Provider);
            }
            *pending = Some((
                result.encoded_bytes,
                result.packet_frames,
                self.call.elapsed_ms()?,
            ));
        }
        if let Some((count, frames, stamp)) = *pending {
            match self
                .call
                .send(&encoded[..count], frames, stamp, stamp.saturating_add(200))?
            {
                0 => {
                    *pending = None;
                    *next += Duration::from_millis(20);
                }
                1 => {}
                _ => return Err(Error::Provider),
            }
        }
        source_capture::read(&self.call, audio)?;
        let Transport::Iax(call) = &self.call.0 else {
            return Err(Error::Provider);
        };
        let (o, epoch, local) = call.test_playout()?;
        *latest = Some((
            o.jitter_delay_samples,
            o.jitter_queued_packets,
            o.jitter_limit_resets,
            o.jitter_overload_drops,
            epoch,
            local,
        ));
        self.call.set_deadline(2_000_000)
    }
}
unsafe extern "C" fn echo_step(context: *mut c_void) -> i32 {
    let echo = unsafe { &*context.cast::<Echo>() };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| echo.step()))
        .is_ok_and(|s| s.is_ok())
    {
        0
    } else {
        echo.turn.lock().unwrap_or_else(|e| e.into_inner()).error = true;
        1
    }
}
#[track_caller]
fn wait_for(echo: &Echo, condition: impl Fn(&Turn) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let turn = echo.turn.lock().unwrap();
        assert!(
            !turn.error,
            "native callback failed before policy confirmation"
        );
        if condition(&turn) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "native echo did not progress: state {}, {} frames, latest {:?}",
            turn.audio.state,
            turn.audio.qualified,
            turn.latest
        );
        drop(turn);
        thread::sleep(Duration::from_millis(2));
    }
}
fn drive(host: &PhoneHost, token: usize, reverse: bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !host.drive(token, reverse).unwrap() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
}

pub(crate) fn echo_pbx() -> (impl Drop, u16) {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/support/iax_pbx.py");
    let mut pbx = Pbx(Command::new("python3")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap());
    let mut address = String::new();
    BufReader::new(pbx.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let port = address
        .trim()
        .parse::<u16>()
        .expect("private Asterisk reported its bound UDP port");
    (pbx, port)
}

fn registered_echo() -> (impl Drop, PhoneHost, u16) {
    let (pbx, port) = echo_pbx();
    (pbx, registered_echo_host(port), port)
}

fn registered_echo_host(port: u16) -> PhoneHost {
    let host = PhoneHost::new(
        NativePaths {
            sip: "/absent/sip".into(),
            iax: test_provider("RPTADV_TEST_PRIVATE_IAX", "librptadviax2.so.2"),
            g711: test_provider("RPTADV_TEST_PRIVATE_G711", "librptadv_codec_g711.so.1"),
            jitter: test_provider(
                "RPTADV_JITTER_TEST_PROVIDER",
                "librptadv_jitter_adapter.so.1",
            ),
        },
        Arc::new(|_| panic!("only the requested outgoing call is admissible")),
    );
    let initial = host
        .prepare(vec![echo_account(port, [30, 85, 140])])
        .unwrap();
    drive(&host, initial, false);
    host.release(initial).unwrap();
    assert_eq!(host.observe(&[1; 16], &[2; 16], 17).unwrap(), 2);
    host
}

fn echo_account(port: u16, jitter_ms: [u32; 3]) -> PreparedAccount {
    echo_account_generation(port, 17, jitter_ms)
}

pub(crate) fn echo_account_generation(
    port: u16,
    generation: u64,
    jitter_ms: [u32; 3],
) -> PreparedAccount {
    PreparedAccount::copy(AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation,
        protocol: Protocol::Iax2,
        server: "127.0.0.1",
        port,
        username: "club-account",
        credential: b"fixture-only",
        jitter_ms,
    })
    .unwrap()
}

fn dial_echo(host: &PhoneHost) -> PrivateCall {
    let mut attempt = host.begin_dial([1; 16], [2; 16], 17, "999").unwrap();
    let deadline = Instant::now() + Duration::from_secs(35);
    loop {
        if let Some(call) = attempt.poll(host).expect("actual authenticated Echo leg") {
            return call;
        }
        assert!(
            Instant::now() < deadline,
            "actual authenticated IAX call timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn registered_iax_account_applies_and_reverses_policy_on_its_attached_echo_call() {
    let (_pbx, host, port) = registered_echo();
    let call = dial_echo(&host);
    let generation = call.generations();
    assert_eq!(generation.0, 17);
    assert_eq!(call.source(), SocketAddr::from(([127, 0, 0, 1], port)));
    let Transport::Iax(native) = &call.0 else {
        panic!("wrong native transport")
    };
    let (_, epoch, local) = native.test_playout().unwrap();
    let before_attach = host
        .prepare(vec![echo_account(port, [20, 85, 160])])
        .unwrap();
    drive(&host, before_attach, false);
    let (_, edited_epoch, edited_local) = native.test_playout().unwrap();
    assert_eq!((edited_epoch, edited_local), (epoch, local));
    drive(&host, before_attach, true);
    host.release(before_attach).unwrap();
    let (_, restored_epoch, restored_local) = native.test_playout().unwrap();
    assert_eq!((restored_epoch, restored_local), (epoch, local));
    assert_eq!(call.generations(), generation);
    let echo = Box::new(Echo {
        call,
        turn: Mutex::new(Turn {
            audio: Audio::default(),
            next: Instant::now(),
            encoded: [0; 160],
            pending: None,
            digit: None,
            latest: None,
            receiving_hangup: false,
            error: false,
        }),
    });
    // Registration joins the callback while its exact Box and peer remain reachable.
    let registration = unsafe {
        echo.call.attach(
            echo_step,
            std::ptr::from_ref(echo.as_ref()).cast_mut().cast(),
        )
    }
    .unwrap();
    // The same live peer cannot acquire a second serial callback owner.
    assert!(matches!(
        unsafe {
            echo.call.attach(
                echo_step,
                std::ptr::from_ref(echo.as_ref()).cast_mut().cast(),
            )
        },
        Err(Error::Retired)
    ));
    wait_for(&echo, |s| {
        s.audio.qualified >= 320 && s.latest.is_some_and(|o| o.0 == 680 && o.1 >= 2)
    });
    let (before, base) = {
        let s = echo.turn.lock().unwrap();
        (s.latest.unwrap(), s.audio.qualified)
    };
    eprintln!(
        "actual private IAX generation {:?} native epoch {} local {} delay {} queued {} qualified {}",
        generation, before.4, before.5, before.0, before.1, base
    );
    let change = host
        .prepare(vec![echo_account(port, [10, 20, 40])])
        .expect("retained actual IAX account must admit a live policy-only edit");
    drive(&host, change, false);
    wait_for(&echo, |s| {
        s.audio.qualified >= base + 1600 && s.latest.is_some_and(|o| o.0 <= 320)
    });
    let forward = {
        let s = echo.turn.lock().unwrap();
        (s.latest.unwrap(), s.audio.qualified)
    };
    assert_eq!(
        (forward.0.2, forward.0.3, forward.0.4, forward.0.5),
        (before.2, before.3, before.4, before.5)
    );
    drive(&host, change, true);
    host.release(change).unwrap();
    wait_for(&echo, |s| s.audio.qualified >= forward.1 + 640);
    assert_eq!(echo.call.generations(), generation);
    assert_eq!(host.observe(&[1; 16], &[2; 16], 17).unwrap(), 2);
    let s = echo.turn.lock().unwrap();
    let restored = s.latest.unwrap();
    assert_eq!(
        (restored.2, restored.3, restored.4, restored.5),
        (before.2, before.3, before.4, before.5)
    );
    eprintln!(
        "actual private IAX live delay {} restored epoch {} original frames {}",
        forward.0.0, restored.4, s.audio.qualified
    );
    drop(s);
    registration.request_stop();
    drop(registration);
    drop(echo);
    let remove = host.prepare(Vec::new()).unwrap();
    drive(&host, remove, false);
    host.release(remove).unwrap();
    assert!(host.observe(&[1; 16], &[2; 16], 17).is_err());
    let deadline = Instant::now() + Duration::from_secs(4);
    while !host.stop().unwrap() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn stopping_one_echo_owner_restores_live_jitter_on_the_other_call() {
    use std::sync::{OnceLock, Weak, mpsc};

    struct StopTurn {
        lease: OnceLock<Weak<super::Registration>>,
        stopped: mpsc::SyncSender<()>,
    }
    unsafe extern "C" fn stop_on_owner(context: *mut c_void) -> i32 {
        // SAFETY: this context outlives the joined registration.
        let turn = unsafe { &*context.cast::<StopTurn>() };
        if let Some(lease) = turn.lease.get().and_then(Weak::upgrade) {
            lease.request_stop();
            drop(lease);
            let _ = turn.stopped.try_send(());
        }
        0
    }

    let (_pbx, host, port) = registered_echo();
    let first = dial_echo(&host);
    let second = dial_echo(&host);
    let delay = |call: &PrivateCall| {
        let Transport::Iax(native) = &call.0 else {
            panic!("expected the selected IAX account");
        };
        native.test_playout().unwrap().0.jitter_delay_samples
    };
    // Neither peer has had a media turn. Native observation reports its initial delay.
    assert_eq!((delay(&first), delay(&second)), (680, 680));
    let (stopped, done) = mpsc::sync_channel(1);
    let turn = StopTurn {
        lease: OnceLock::new(),
        stopped,
    };
    // SAFETY: the registration is dropped before its stable callback context.
    let lease = Arc::new(
        unsafe { second.attach(stop_on_owner, std::ptr::from_ref(&turn).cast_mut().cast()) }
            .unwrap(),
    );
    assert!(turn.lease.set(Arc::downgrade(&lease)).is_ok());
    lease.wake();
    done.recv_timeout(Duration::from_secs(5)).unwrap();

    // The second peer is still live, but its stopped owner cannot acknowledge an edit.
    let policy = || {
        host.prepare(vec![echo_account(port, [10, 20, 40])])
            .unwrap()
    };
    let edit = policy();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut result = host.drive(edit, false);
    while result == Ok(false) {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
        result = host.drive(edit, false);
    }
    assert_eq!(result, Err(Error::Provider));
    assert_eq!(
        delay(&first),
        680,
        "restore the first peer before reporting failure"
    );
    assert!(second.live());
    let Transport::Iax(stopped_call) = &second.0 else {
        unreachable!()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !stopped_call.test_policy_pending() {
        assert!(!host.drive(edit, true).unwrap());
        assert!(
            Instant::now() < deadline,
            "reconciliation must reach the stopped owner"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        stopped_call.test_change_delays([20, 40, 100]),
        Err(Error::Provider),
        "a second request cannot overwrite the pending policy edit",
    );
    // Detach joins the stopped callback and resolves the edit queued for that exact peer.
    drop(lease);
    assert_eq!(delay(&second), 680);
    drive(&host, edit, true);
    host.release(edit).unwrap();

    let retry = policy();
    drive(&host, retry, false);
    host.release(retry).unwrap();
    assert_eq!((delay(&first), delay(&second)), (160, 160));

    unsafe extern "C" fn final_turn(context: *mut c_void) -> i32 {
        let seen = unsafe { &*context.cast::<mpsc::SyncSender<()>>() };
        let _ = seen.try_send(());
        -1
    }
    let (seen, callback) = mpsc::sync_channel::<()>(1);
    // SAFETY: the sender is stable until the native owner has joined.
    let attach = |call: &PrivateCall| unsafe {
        call.attach(final_turn, std::ptr::from_ref(&seen).cast_mut().cast())
    };
    // The released native peer permits one attachment during its lifetime. Each
    // refusal must release the host reservation so the next attempt reaches the provider.
    for _ in 0..2 {
        assert!(matches!(attach(&second), Err(Error::Provider)));
    }
    assert!(matches!(
        callback.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    let active = attach(&first).unwrap();
    callback.recv_timeout(Duration::from_secs(5)).unwrap();
    let Transport::Iax(finished_call) = &first.0 else {
        unreachable!()
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    while first.live() {
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(finished_call.test_change_delays([20, 40, 100]), Ok(()));
    drop(active);
    assert!(!first.live());
    assert_eq!(finished_call.test_change_delays([20, 40, 100]), Ok(()));
    assert!(matches!(attach(&first), Err(Error::Retired)));
    assert!(second.live());
    assert_eq!(host.observe(&[1; 16], &[2; 16], 17).unwrap(), 2);
    stopped_call.test_dispatch_refuses_unavailable_owner();
    stopped_call.test_finish_source().unwrap();
    assert!(!second.live());
    assert_eq!(second.reset_encoder(), Err(Error::Retired));
    drop((first, second));
    let remove = host.prepare(Vec::new()).unwrap();
    drive(&host, remove, false);
    host.release(remove).unwrap();
}

#[test]
fn incompatible_source_sink_retires_only_its_authenticated_iax_call() {
    type Sink = abi::rptadv_peer_source_sink_v1;
    const DIGIT_EXTENT: u32 =
        (std::mem::offset_of!(Sink, digit) + size_of::<abi::rptadv_peer_source_digit_v1>()) as u32;
    type Case = (&'static str, u32, fn(&mut Sink));
    let cases: [Case; 9] = [
        ("unexpected completion", 1, |_| {}),
        ("short digit tail", 0, |s| s.struct_size = DIGIT_EXTENT - 1),
        ("unknown ABI", 0, |s| s.abi_version = 2),
        ("missing epoch", 0, |s| s.host_clock_epoch = 0),
        ("missing audio", 0, |s| s.audio_timed = None),
        ("missing gap", 0, |s| s.gap = None),
        ("missing digit", 0, |s| s.digit = None),
        ("missing discontinuity", 0, |s| {
            s.source_discontinuity = None
        }),
        ("changed epoch", 0, |s| {
            s.host_clock_epoch = if s.host_clock_epoch == 1 { 2 } else { 1 }
        }),
    ];
    let (_pbx, host, _) = registered_echo();
    for (label, completion, edit) in cases {
        let call = dial_echo(&host);
        // Older consumers legitimately supply just the complete prefix through digit.
        let mut prior = Audio::default();
        source_capture::read_with(&call, &mut prior, 0, |s| s.struct_size = DIGIT_EXTENT).unwrap();
        assert_eq!(prior.state, 1, "{label}");
        let mut failed = Audio::default();
        assert_eq!(
            source_capture::read_with(&call, &mut failed, completion, edit),
            Err(Error::Provider),
            "{label}"
        );
        assert_eq!(failed.state, 3, "{label}");
        assert!(!call.live(), "{label}");
        assert_eq!(
            source_capture::read(&call, &mut failed),
            Err(Error::Retired),
            "{label}"
        );
        assert_eq!(
            (
                failed.original,
                failed.concealed,
                failed.gaps,
                failed.resets
            ),
            (0, 0, 0, 0),
            "{label}"
        );
        assert!(failed.digits.is_empty(), "{label}");
        assert_eq!(host.observe(&[1; 16], &[2; 16], 17).unwrap(), 2, "{label}");
    }
    let successor = dial_echo(&host);
    let mut audio = Audio::default();
    source_capture::read(&successor, &mut audio).unwrap();
    assert_eq!(audio.state, 1);
    let Transport::Iax(native) = &successor.0 else {
        unreachable!()
    };
    native.test_refuse_encoder_without_egress_epoch();
    drop(successor);
    let remove = host.prepare(Vec::new()).unwrap();
    drive(&host, remove, false);
    host.release(remove).unwrap();
}

#[test]
fn terminal_sink_reply_retires_the_iax_call_retrying_its_reset() {
    unsafe extern "C" fn retire_reset(context: *mut c_void) -> i32 {
        // The terminating consumer records the offer before reporting retirement.
        unsafe { &mut *context.cast::<Audio>() }.resets += 1;
        -1
    }

    let (_pbx, host, _) = registered_echo();
    let reset_call = dial_echo(&host);

    let mut reset = Audio {
        refuse_first_reset: true,
        ..Audio::default()
    };
    source_capture::read(&reset_call, &mut reset).unwrap();
    assert!(!reset.refuse_first_reset);
    assert_eq!((reset.state, reset.resets), (1, 0));
    assert_eq!(
        source_capture::read_with(&reset_call, &mut reset, 0, |s| {
            s.source_discontinuity = Some(retire_reset);
        }),
        Err(Error::Provider)
    );
    assert_eq!((reset.state, reset.resets), (3, 1));

    assert!(!reset_call.live());
    assert_eq!(reset_call.reset_encoder(), Err(Error::Retired));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 17).unwrap(), 2);
    drop(reset_call);
    let remove = host.prepare(Vec::new()).unwrap();
    drive(&host, remove, false);
    host.release(remove).unwrap();
}

#[test]
fn authenticated_incoming_iax_source_delivers_native_digits_and_playback() {
    use std::io::Write;
    use std::sync::mpsc;

    unsafe extern "C" fn retire_digit(context: *mut c_void, symbol: u32) -> i32 {
        unsafe { &mut *context.cast::<Audio>() }
            .digits
            .push(symbol as u8);
        -1
    }

    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/support/iax_pbx.py");
    let mut pbx = Pbx(Command::new("python3")
        .arg(script)
        .arg("--managed-call-with-loss")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap());
    let mut replies = BufReader::new(pbx.0.stdout.take().unwrap());
    let mut line = String::new();
    assert_ne!(replies.read_line(&mut line).unwrap(), 0);
    let port: u16 = line.trim().parse().unwrap();
    let (send, receive) = mpsc::sync_channel(1);
    let host = PhoneHost::new(
        NativePaths {
            sip: "/absent/sip".into(),
            iax: test_provider("RPTADV_TEST_PRIVATE_IAX", "librptadviax2.so.2"),
            g711: test_provider("RPTADV_TEST_PRIVATE_G711", "librptadv_codec_g711.so.1"),
            jitter: test_provider(
                "RPTADV_JITTER_TEST_PROVIDER",
                "librptadv_jitter_adapter.so.1",
            ),
        },
        Arc::new(move |call| {
            assert!(
                send.try_send(call).is_ok(),
                "one authenticated incoming call"
            );
        }),
    );
    let row = PreparedAccount::copy(AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation: 17,
        protocol: Protocol::Iax2,
        server: "127.0.0.1",
        port,
        username: "club-account",
        credential: b"fixture-only",
        jitter_ms: [30, 85, 140],
    })
    .unwrap();
    let token = host.prepare(vec![row]).unwrap();
    drive(&host, token, false);
    host.release(token).unwrap();
    assert_eq!(host.observe(&[1; 16], &[2; 16], 17).unwrap(), 2);

    let mut channel = None;
    let mut pbx_step = |step: &str| {
        let input = pbx.0.stdin.as_mut().unwrap();
        writeln!(input, "{step}").unwrap();
        input.flush().unwrap();
        line.clear();
        assert_ne!(replies.read_line(&mut line).unwrap(), 0);
        let (completed, name) = line.trim_end().split_once(' ').unwrap();
        assert_eq!(completed, step);
        assert!(name.starts_with("IAX2/club-account-"));
        if step == "dial" {
            assert!(channel.is_none());
            channel = Some(name.to_owned());
        }
        assert_eq!(channel.as_deref(), Some(name));
        if step == "hangup" {
            channel = None;
        }
    };
    pbx_step("dial");
    let call = receive
        .recv_timeout(Duration::from_secs(6))
        .expect("authenticated incoming call");
    assert_eq!(call.generations().0, 17);
    assert_eq!(call.source(), SocketAddr::from(([127, 0, 0, 1], port)));
    // A status-only read before installing the sink leaves source delivery ready.
    let mut status = unsafe { std::mem::zeroed() };
    unsafe { call.read(0, std::ptr::null(), &mut status) }.unwrap();
    assert_eq!((status.state, status.progress, status.activity), (1, 0, 0));
    let echo = Box::new(Echo {
        call,
        turn: Mutex::new(Turn {
            audio: Audio {
                refuse_first_digit: true,
                refuse_first_reset: true,
                gap_offers: Some(Vec::new()),
                ..Audio::default()
            },
            next: Instant::now(),
            encoded: [0; 160],
            pending: None,
            digit: None,
            latest: None,
            receiving_hangup: false,
            error: false,
        }),
    });
    let registration = unsafe {
        echo.call.attach(
            echo_step,
            std::ptr::from_ref(echo.as_ref()).cast_mut().cast(),
        )
    }
    .unwrap();
    wait_for(&echo, |turn| turn.latest.is_some());
    pbx_step("wait-digit");
    echo.turn.lock().unwrap().digit = Some(b'9');
    registration.wake();
    pbx_step("heard-digit");
    pbx_step("wrong");
    pbx_step("beforeauth");
    wait_for(&echo, |turn| {
        turn.audio.digits.len() >= 9
            && turn.audio.qualified >= 1280
            && turn.audio.gap_offers.as_ref().unwrap().len() >= 2
    });
    {
        let turn = echo.turn.lock().unwrap();
        assert!(!turn.audio.refuse_first_digit);
        assert!(!turn.audio.refuse_first_reset);
        assert!(turn.audio.resets > 0);
        let offers = turn.audio.gap_offers.as_ref().unwrap();
        assert_eq!(offers[0].1, 160, "one omitted G.711 packet");
        assert_eq!(
            offers[1],
            (offers[0].0 + 80, 80),
            "only uncredited loss is retried"
        );
        assert!(
            turn.audio.digits == b"741#0000#",
            "a refused digit must be retried in order"
        );
    }
    echo.turn.lock().unwrap().audio.hold_digits = true;
    pbx_step("attach");
    wait_for(&echo, |turn| turn.audio.first_held_digit.is_some());
    let (prior_resets, prior_pcm) = {
        let turn = echo.turn.lock().unwrap();
        let (symbol, resets) = turn.audio.first_held_digit.unwrap();
        assert_eq!(symbol, b'*');
        (resets, turn.audio.qualified)
    };

    // With the control symbol refused, the native owner services playback without
    // delivering it. Nine subsequent paced digits outlast its media age limit.
    pbx_step("beforeattach");
    pbx_step("wrong");
    wait_for(&echo, |turn| turn.audio.resets > prior_resets);
    {
        let mut turn = echo.turn.lock().unwrap();
        assert_eq!(turn.audio.digits, b"741#0000#");
        assert_eq!(turn.audio.qualified, prior_pcm);
        turn.audio.hold_digits = false;
    }
    registration.wake();
    let expected = b"741#0000#*3#741#0000#";
    wait_for(&echo, |turn| turn.audio.digits.len() >= expected.len());
    {
        let turn = echo.turn.lock().unwrap();
        assert_eq!(turn.audio.digits, expected);
        assert_eq!(
            turn.audio.qualified, prior_pcm,
            "expired playback must stay retired"
        );
    }
    pbx_step("joined");
    wait_for(&echo, |turn| turn.audio.qualified > prior_pcm);
    echo.turn.lock().unwrap().receiving_hangup = true;
    pbx_step("hangup");
    registration.wake();
    wait_for(&echo, |turn| turn.audio.state == 3);
    assert!(!echo.call.live());

    let change = host
        .prepare(vec![echo_account(port, [20, 85, 160])])
        .unwrap();
    drive(&host, change, false);
    assert_eq!(echo.call.reset_encoder(), Err(Error::Retired));

    registration.request_stop();
    drop(registration);
    drive(&host, change, true);
    host.release(change).unwrap();
    assert_eq!(echo.call.reset_encoder(), Err(Error::Retired));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 17).unwrap(), 2);
    let successor = dial_echo(&host);
    assert_eq!(successor.generations().0, 17);
    assert_ne!(successor.generations().1, echo.call.generations().1);
    crate::selection::dial_tests::a_final_call_is_rejected_when_readiness_changes(&host, successor);
    drop(echo);

    // Use the same confirmed inbound dialplan to retry a digit against a retiring sink.
    pbx_step("dial");
    let digit_call = receive.recv_timeout(Duration::from_secs(6)).unwrap();
    let mut digit = Audio {
        hold_digits: true,
        ..Audio::default()
    };
    thread::scope(|scope| {
        scope.spawn(|| pbx_step("attach"));
        let deadline = Instant::now() + Duration::from_secs(6);
        while digit.first_held_digit.is_none() {
            source_capture::read(&digit_call, &mut digit).unwrap();
            assert!(
                Instant::now() < deadline,
                "the PBX attach step must offer its first digit"
            );
            thread::sleep(Duration::from_millis(2));
        }
    });
    assert_eq!(digit.first_held_digit.unwrap().0, b'*');
    assert!(digit.digits.is_empty());
    assert_eq!(
        source_capture::read_with(&digit_call, &mut digit, 0, |s| {
            s.digit = Some(retire_digit);
        }),
        Err(Error::Provider)
    );
    assert_eq!((digit.state, digit.digits.as_slice()), (3, b"*".as_slice()));
    assert!(!digit_call.live());
    assert_eq!(digit_call.reset_encoder(), Err(Error::Retired));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 17).unwrap(), 2);
    drop(digit_call);

    let remove = host.prepare(Vec::new()).unwrap();
    drive(&host, remove, false);
    host.release(remove).unwrap();
}

pub(crate) fn incoming_offer_pbx() -> (impl FnMut(), u16) {
    let (mut pbx, mut replies, port) = iax_pbx_with_mode("--managed-call");
    let offer = move || {
        assert_eq!(
            concurrent_iax_command(&mut pbx, &mut replies, "offer"),
            "offer"
        )
    };
    (offer, port)
}

fn concurrent_iax_pbx() -> (Pbx, impl BufRead, u16) {
    iax_pbx_with_mode("--concurrent-outgoing")
}

fn iax_pbx_with_mode(mode: &str) -> (Pbx, impl BufRead, u16) {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/support/iax_pbx.py");
    let mut pbx = Pbx(Command::new("python3")
        .arg(script)
        .arg(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap());
    let mut replies = BufReader::new(pbx.0.stdout.take().unwrap());
    let mut line = String::new();
    assert_ne!(replies.read_line(&mut line).unwrap(), 0);
    let port: u16 = line.trim().parse().unwrap();
    (pbx, replies, port)
}

fn concurrent_iax_command(pbx: &mut Pbx, replies: &mut impl BufRead, command: &str) -> String {
    use std::io::Write;

    let input = pbx.0.stdin.as_mut().unwrap();
    writeln!(input, "{command}").unwrap();
    input.flush().unwrap();
    let mut line = String::new();
    assert_ne!(replies.read_line(&mut line).unwrap(), 0);
    line.trim_end().to_owned()
}

fn wait_for_held_iax_dial(
    host: &PhoneHost,
    attempt: &mut DialAttempt,
    pbx_command: &mut impl FnMut(&str) -> String,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        assert!(attempt.poll(host).unwrap().is_none(), "held leg answered");
        let reply = pbx_command("held");
        assert!(Instant::now() < deadline, "PBX did not hold the exact dial");
        if reply != "-" {
            assert!(reply.starts_with("IAX2/"));
            return reply;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// An unanswered authenticated NEW must not block a second dial on the same account.
#[test]
fn registered_iax_second_new_completes_while_first_is_unanswered() {
    let (mut pbx, mut replies, port) = concurrent_iax_pbx();
    let host = registered_echo_host(port);
    let mut pbx_command = |command: &str| concurrent_iax_command(&mut pbx, &mut replies, command);
    let mut first = host.begin_dial([1; 16], [2; 16], 17, "998").unwrap();
    let held = wait_for_held_iax_dial(&host, &mut first, &mut pbx_command);
    let mut second = host.begin_dial([1; 16], [2; 16], 17, "999").unwrap();
    let limit = Instant::now() + Duration::from_secs(4);
    let mut echo_call = loop {
        assert!(first.poll(&host).unwrap().is_none(), "held leg answered");
        if let Some(call) = second.poll(&host).unwrap() {
            break Some(call);
        }
        if Instant::now() >= limit {
            break None;
        }
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        pbx_command("held"),
        held,
        "first authenticated call must still be held"
    );
    let second_while_first_pending = echo_call.is_some();
    drop(first);
    let first_ended_by_cancel = pbx_command("wait-held-ended") == "ended";
    // On the serial baseline the second leg can finish after the first provider timeout.
    // Keep the media and withdrawal witnesses on both sides of the final assertion.
    let limit = Instant::now() + Duration::from_secs(12);
    let call = loop {
        if let Some(call) = echo_call.take() {
            break call;
        }
        echo_call = second
            .poll(&host)
            .expect("second Echo dial reaches a terminal success");
        assert!(
            Instant::now() < limit,
            "second Echo dial did not complete after cancellation"
        );
        thread::sleep(Duration::from_millis(5));
    };
    drop(second);
    assert_eq!(call.generations().0, 17);
    assert_eq!(call.source(), SocketAddr::from(([127, 0, 0, 1], port)));
    let echo = Box::new(Echo {
        call,
        turn: Mutex::new(Turn {
            audio: Audio::default(),
            next: Instant::now(),
            encoded: [0; 160],
            pending: None,
            digit: None,
            latest: None,
            receiving_hangup: false,
            error: false,
        }),
    });
    let registration = unsafe {
        echo.call.attach(
            echo_step,
            std::ptr::from_ref(echo.as_ref()).cast_mut().cast(),
        )
    }
    .unwrap();
    wait_for(&echo, |turn| turn.audio.qualified >= 320);
    let qualified_frames = echo.turn.lock().unwrap().audio.qualified;
    registration.request_stop();
    drop(registration);
    drop(echo);
    if !first_ended_by_cancel {
        assert_eq!(pbx_command("cleanup-held"), "ended");
    }
    assert_eq!(pbx_command("wait-all-ended"), "ended");
    let remove = host.prepare(Vec::new()).unwrap();
    drive(&host, remove, false);
    host.release(remove).unwrap();
    assert!(host.observe(&[1; 16], &[2; 16], 17).is_err());
    let limit = Instant::now() + Duration::from_secs(4);
    while !host.stop().unwrap() {
        assert!(Instant::now() < limit);
        thread::sleep(Duration::from_millis(2));
    }
    drop(replies);
    drop(pbx.0.stdin.take());
    assert!(pbx.0.wait().unwrap().success());
    eprintln!(
        "IAX_TWO_NEW_CLOSED first_held=true second_connected=true second_while_first_pending={second_while_first_pending} first_ended_by_cancel={first_ended_by_cancel} g711_frames={qualified_frames} withdrawn=true account_joined=true pbx_joined=true"
    );
    assert!(
        second_while_first_pending && first_ended_by_cancel,
        "second IAX NEW must complete while the first waits, and cancellation must retire only the first"
    );
}

#[test]
fn confirmed_iax_withdrawal_retires_prepared_egress_and_held_source() {
    let (_pbx, host, _) = registered_echo();
    let tx = dial_echo(&host);
    let encoder = dial_echo(&host);
    let rx = dial_echo(&host);

    let mut packet = [0; 160];
    let mut encoded: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
    encoded.struct_size = size_of::<abi::rptadv_codec_encode_result_v1>() as u32;
    assert_eq!(
        tx.prepare(&[0.25; 160], &mut packet, 0, &mut encoded),
        Ok(0)
    );
    assert_eq!((encoded.encoded_bytes, encoded.packet_frames), (160, 160));
    let stamp = tx.elapsed_ms().unwrap();

    let mut capture = Audio {
        refuse_first_reset: true,
        ..Audio::default()
    };
    source_capture::read(&rx, &mut capture).unwrap();
    assert!(
        !capture.refuse_first_reset,
        "the sink must have held the first reset"
    );
    assert_eq!((capture.state, capture.resets), (1, 0));

    let remove = host.prepare(Vec::new()).unwrap();
    drive(&host, remove, false);
    host.release(remove).unwrap();
    assert!(host.observe(&[1; 16], &[2; 16], 17).is_err());

    assert_eq!(
        tx.send(
            &packet,
            encoded.packet_frames,
            stamp,
            stamp.saturating_add(200)
        ),
        Err(Error::Provider)
    );
    assert_eq!(encoder.reset_encoder(), Err(Error::Provider));
    assert_eq!(
        source_capture::read(&rx, &mut capture),
        Err(Error::Provider)
    );
    assert_eq!(
        (
            capture.state,
            capture.resets,
            capture.original,
            capture.gaps
        ),
        (3, 0, 0, 0)
    );
    for call in [&tx, &encoder, &rx] {
        assert!(!call.live());
        assert_eq!(call.reset_encoder(), Err(Error::Retired));
    }
}

#[test]
fn withdrawing_an_iax_account_drains_its_unanswered_native_dial() {
    let (mut pbx, mut replies, port) = concurrent_iax_pbx();
    let host = registered_echo_host(port);
    let mut pbx_command = |command: &str| concurrent_iax_command(&mut pbx, &mut replies, command);
    let started = Instant::now();
    let mut attempt = host.begin_dial([1; 16], [2; 16], 17, "998").unwrap();
    let held = wait_for_held_iax_dial(&host, &mut attempt, &mut pbx_command);

    // Keep the attempt alive so withdrawal, rather than caller cancellation,
    // drives the outstanding native token to completion.
    let withdrawal = host.prepare(Vec::new()).unwrap();
    drive(&host, withdrawal, false);
    host.release(withdrawal).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "account retirement must complete before the 10-second dial timeout"
    );
    assert!(matches!(attempt.poll(&host), Err(Error::Retired)));
    assert_eq!(
        pbx_command("wait-all-ended"),
        "ended",
        "{held} survived account withdrawal"
    );
    assert!(host.stop_within(Duration::from_secs(4)).unwrap());
    drop(replies);
    drop(pbx.0.stdin.take());
    assert!(pbx.0.wait().unwrap().success());
}

#[test]
fn synchronous_iax_worker_drops_retired_dials_and_delivers_the_next_answer() {
    use crate::{
        JitterProvider,
        accounts::Route,
        iax::{Bank, IaxClient},
        selection::{DialReply, Incoming},
    };
    use std::{
        collections::BTreeMap,
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
    };

    let (mut pbx, mut replies, port) = concurrent_iax_pbx();
    let remote = SocketAddr::from(([127, 0, 0, 1], port));
    let mut client = IaxClient::open(
        &test_provider("RPTADV_TEST_PRIVATE_IAX", "librptadviax2.so.2"),
        &test_provider("RPTADV_TEST_PRIVATE_G711", "librptadv_codec_g711.so.1"),
    )
    .unwrap();
    client.omit_optional_dial_extension_for_test();
    let jitter = test_provider(
        "RPTADV_JITTER_TEST_PROVIDER",
        "librptadv_jitter_adapter.so.1",
    );
    // SAFETY: the fixture uses the pinned released native jitter descriptor.
    let jitter = unsafe { JitterProvider::load(&jitter) }.unwrap();
    let incoming: Incoming = Arc::new(|_| panic!("fixture only originates calls"));
    let account = Arc::new(echo_account(port, [20, 40, 100]));
    let local = account.port_id().to_string();
    let binding = account.account_id().to_string();
    let route = Arc::new(Route::new(account, remote).unwrap());
    let mut bank = Bank::default();
    let settle = |bank: &mut Bank, until: fn(&Bank) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !until(bank) {
            bank.service(Some(&client), &jitter, &incoming).unwrap();
            assert!(
                Instant::now() < deadline,
                "IAX account did not settle: {:?}",
                bank.states()
            );
            thread::sleep(Duration::from_millis(5));
        }
    };
    bank.select(BTreeMap::from([(binding.clone(), route)]))
        .unwrap();
    settle(&mut bank, |bank| bank.states().0);
    let dial = |destination: &str, cancel: &Arc<AtomicBool>| {
        let (reply, response) = mpsc::sync_channel(1);
        let mut handoff = bank
            .dial(
                &local,
                &binding,
                17,
                destination.into(),
                Arc::clone(cancel),
                reply,
            )
            .unwrap();
        assert_eq!(handoff.submit(), Ok(true));
        response
    };

    let cancel_held = Arc::new(AtomicBool::new(false));
    let held = dial("998", &cancel_held);
    let deadline = Instant::now() + Duration::from_secs(4);
    while concurrent_iax_command(&mut pbx, &mut replies, "held") == "-" {
        assert!(
            Instant::now() < deadline,
            "PBX did not receive the held dial"
        );
        thread::sleep(Duration::from_millis(5));
    }
    // The acknowledged Wait extension keeps the synchronous account owner inside dial.
    let cancel_queued = Arc::new(AtomicBool::new(false));
    let queued = dial("999", &cancel_queued);
    cancel_queued.store(true, Ordering::Release);
    cancel_held.store(true, Ordering::Release);
    assert_eq!(
        concurrent_iax_command(&mut pbx, &mut replies, "cleanup-held"),
        "ended"
    );
    assert!(matches!(
        held.recv_timeout(Duration::from_secs(12)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    assert!(matches!(
        queued.recv_timeout(Duration::from_secs(2)),
        Ok(DialReply::Final(Err(Error::Retired)))
    ));

    let successor = dial("999", &Arc::new(AtomicBool::new(false)));
    let Ok(DialReply::Final(Ok(call))) = successor.recv_timeout(Duration::from_secs(12)) else {
        panic!("the same registered account must deliver its next native answer");
    };
    let Transport::Iax(native) = &call.0 else {
        panic!("the successor must use the selected IAX account");
    };
    assert!(call.established());
    assert_eq!(call.rate(), 8000);
    // Before the first media turn, 40 ms of default playout at 8 kHz is 320 samples.
    assert_eq!(native.test_playout().unwrap().0.jitter_delay_samples, 320);
    assert_eq!(call.source(), remote);
    assert_eq!(call.generations().0, 17);
    let (actual_local, actual_binding, _) = call.identity();
    assert_eq!(
        (actual_local, actual_binding),
        (local.as_str(), binding.as_str())
    );
    drop(call);
    assert_eq!(
        concurrent_iax_command(&mut pbx, &mut replies, "wait-all-ended"),
        "ended"
    );

    bank.select(BTreeMap::new()).unwrap();
    settle(&mut bank, Bank::empty);
}

/// Retry ordinary registration and release without replacing the uncertain listener.
#[test]
fn iax_registration_and_withdrawal_recover_on_the_same_socket_after_outage() {
    use crate::{
        JitterProvider,
        accounts::Route,
        iax::{Bank, IaxClient},
        selection::{DialReply, Incoming},
    };
    use std::{
        collections::{BTreeMap, BTreeSet},
        io::ErrorKind,
        net::UdpSocket,
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
    };

    let (mut pbx, mut replies, pbx_port) = iax_pbx_with_mode("--concurrent-short-registration");
    let upstream = SocketAddr::from(([127, 0, 0, 1], pbx_port));
    let relay = UdpSocket::bind("127.0.0.1:0").unwrap();
    relay
        .set_read_timeout(Some(Duration::from_millis(30)))
        .unwrap();
    let endpoint = relay.local_addr().unwrap();
    let forwarding = AtomicBool::new(false);
    let stopped = AtomicBool::new(false);
    let client_sockets = Mutex::new(BTreeSet::new());

    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let client = IaxClient::open(
        &test_provider("RPTADV_TEST_PRIVATE_IAX", "librptadviax2.so.2"),
        &test_provider("RPTADV_TEST_PRIVATE_G711", "librptadv_codec_g711.so.1"),
    )
    .unwrap();
    let jitter = test_provider(
        "RPTADV_JITTER_TEST_PROVIDER",
        "librptadv_jitter_adapter.so.1",
    );
    // SAFETY: The fixture uses the pinned native jitter adapter from the local SDK.
    let jitter = unsafe { JitterProvider::load(&jitter) }.unwrap();
    let incoming: Incoming = Arc::new(|_| panic!("registration recovery should not admit a call"));

    let route = |generation, remote: SocketAddr| {
        let account = PreparedAccount::copy(AccountRow {
            port_id: [1; 16],
            account_id: [2; 16],
            generation,
            protocol: Protocol::Iax2,
            server: "127.0.0.1",
            port: remote.port(),
            username: "club-account",
            credential: b"fixture-only",
            jitter_ms: [20, 40, 100],
        })
        .unwrap();
        Arc::new(Route::new(Arc::new(account), remote).unwrap())
    };
    let initial = route(17, endpoint);
    let id = initial.account.account_id().to_string();
    let port = initial.account.port_id().to_string();
    let rows = |row| BTreeMap::from([(id.clone(), row)]);
    let drive = |bank: &mut Bank, label, ready: &dyn Fn(&Bank) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            bank.service(Some(&client), &jitter, &incoming).unwrap();
            if ready(bank) {
                break;
            }
            assert!(Instant::now() < deadline, "{label}: {:?}", bank.states());
            thread::sleep(Duration::from_millis(5));
        }
    };
    let dial = |bank: &Bank, port: &str, generation| {
        let (reply, _) = mpsc::sync_channel(1);
        bank.dial(
            port,
            &id,
            generation,
            "999".into(),
            Arc::new(AtomicBool::new(false)),
            reply,
        )
    };

    thread::scope(|scope| {
        let _stop = Stop(&stopped);
        scope.spawn(|| {
            let mut bytes = [0; 4096];
            let mut controller = None;
            while !stopped.load(Ordering::Acquire) {
                match relay.recv_from(&mut bytes) {
                    Ok((length, address)) if address == upstream => {
                        if let Some(controller) =
                            controller.filter(|_| forwarding.load(Ordering::Acquire))
                        {
                            relay.send_to(&bytes[..length], controller).unwrap();
                        }
                    }
                    Ok((length, address)) if address.ip().is_loopback() => {
                        client_sockets.lock().unwrap().insert(address);
                        controller = Some(address);
                        if forwarding.load(Ordering::Acquire) {
                            relay.send_to(&bytes[..length], upstream).unwrap();
                        }
                    }
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                        ) => {}
                    Err(error) => panic!("IAX loopback relay failed: {error}"),
                }
            }
        });

        let mut bank = Bank::default();
        let failed = |bank: &Bank| bank.states() == (false, vec![(id.clone(), 17, 4)]);
        bank.select(rows(Arc::clone(&initial))).unwrap();
        drive(
            &mut bank,
            "first registration must expire without a registrar response",
            &failed,
        );
        assert!(matches!(dial(&bank, &port, 17), Err(Error::Retired)));
        let socket = {
            let observed = client_sockets.lock().unwrap();
            assert_eq!(observed.len(), 1);
            *observed.iter().next().unwrap()
        };

        forwarding.store(true, Ordering::Release);
        bank.select(rows(Arc::clone(&initial))).unwrap();
        let registered = |bank: &Bank| bank.states() == (true, vec![(id.clone(), 17, 2)]);
        drive(
            &mut bank,
            "registration must recover on the original account",
            &registered,
        );
        let mut before_renewal = dial(&bank, &port, 17).unwrap();
        forwarding.store(false, Ordering::Release);
        drive(
            &mut bank,
            "the granted lease must trigger renewal without another selection",
            &|bank| bank.states() == (false, vec![(id.clone(), 17, 1)]),
        );
        drive(
            &mut bank,
            "unanswered renewal must close admission",
            &failed,
        );
        assert_eq!(before_renewal.submit(), Err(Error::Retired));
        assert!(matches!(dial(&bank, &port, 17), Err(Error::Retired)));

        forwarding.store(true, Ordering::Release);
        bank.select(rows(Arc::clone(&initial))).unwrap();
        drive(
            &mut bank,
            "the same account must renew after the outage",
            &registered,
        );
        assert_eq!(*client_sockets.lock().unwrap(), BTreeSet::from([socket]));

        let alternate = UdpSocket::bind("127.0.0.1:0").unwrap();
        assert_eq!(
            bank.select(rows(route(17, alternate.local_addr().unwrap()))),
            Err(Error::Input)
        );
        assert!(registered(&bank));
        assert!(matches!(dial(&bank, &port, 16), Err(Error::Retired)));
        let other_port = uuid::Uuid::from_bytes([3; 16]).to_string();
        assert!(matches!(dial(&bank, &other_port, 17), Err(Error::Retired)));
        let mut retained_dial = dial(&bank, &port, 17).unwrap();
        let (reply, queued) = mpsc::sync_channel(1);
        let mut handoff = bank
            .dial(
                &port,
                &id,
                17,
                "999".into(),
                Arc::new(AtomicBool::new(false)),
                reply,
            )
            .unwrap();

        let (reply, pending) = mpsc::sync_channel(1);
        let mut started = bank
            .dial(
                &port,
                &id,
                17,
                "998".into(),
                Arc::new(AtomicBool::new(false)),
                reply,
            )
            .unwrap();
        assert_eq!(started.submit(), Ok(true));
        let deadline = Instant::now() + Duration::from_secs(4);
        while concurrent_iax_command(&mut pbx, &mut replies, "held") == "-" {
            assert!(
                Instant::now() < deadline,
                "PBX did not observe the unanswered dial"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(pending.try_recv(), Err(mpsc::TryRecvError::Empty)));

        let policy = bank.hold_policy_ack_for_test(&id);
        bank.select(BTreeMap::new()).unwrap();
        // The handoff was prepared while ready. Its dial reaches the FIFO behind withdrawal.
        assert_eq!(handoff.submit(), Ok(true));
        forwarding.store(false, Ordering::Release);
        assert_eq!(policy.recv_timeout(Duration::from_secs(8)), Ok(Ok(())));
        drive(
            &mut bank,
            "withdrawal must start on the original owner",
            &|bank| bank.states() == (false, vec![(id.clone(), 17, 3)]),
        );
        // Reselecting the exact account cannot revive the withdrawing owner.
        bank.select(rows(Arc::clone(&initial))).unwrap();
        assert!(!bank.states().0);
        assert!(matches!(dial(&bank, &port, 17), Err(Error::Retired)));
        bank.select(BTreeMap::new()).unwrap();
        drive(
            &mut bank,
            "unanswered withdrawal must keep the uncertain owner",
            &failed,
        );
        assert!(!bank.empty());
        assert!(matches!(dial(&bank, &port, 17), Err(Error::Retired)));
        assert_eq!(retained_dial.submit(), Err(Error::Retired));
        assert!(
            matches!(
                pending.recv_timeout(Duration::from_secs(6)),
                Ok(DialReply::Final(Err(Error::Retired)))
            ),
            "the uncertain account must explicitly retire its outstanding native dial"
        );
        assert!(matches!(
            queued.recv_timeout(Duration::from_secs(2)),
            Ok(DialReply::Final(Err(Error::Retired)))
        ));

        forwarding.store(true, Ordering::Release);
        bank.select(BTreeMap::new()).unwrap();
        drive(
            &mut bank,
            "withdrawal must join after a valid retry",
            &Bank::empty,
        );
        assert_eq!(*client_sockets.lock().unwrap(), BTreeSet::from([socket]));

        bank.select(rows(route(18, endpoint))).unwrap();
        drive(
            &mut bank,
            "a later generation must register after cleanup",
            &|bank| bank.states() == (true, vec![(id.clone(), 18, 2)]),
        );
        assert!(matches!(dial(&bank, &port, 17), Err(Error::Retired)));
        let mut prior_generation = dial(&bank, &port, 18).unwrap();
        bank.select(rows(route(19, endpoint))).unwrap();
        drive(
            &mut bank,
            "replacing a ready account must register its new generation",
            &|bank| bank.states() == (true, vec![(id.clone(), 19, 2)]),
        );
        assert_eq!(prior_generation.submit(), Err(Error::Retired));
        assert!(matches!(dial(&bank, &port, 18), Err(Error::Retired)));
        assert!(dial(&bank, &port, 19).is_ok());
        bank.select(BTreeMap::new()).unwrap();
        drive(&mut bank, "new generation must withdraw", &Bank::empty);
    });
}

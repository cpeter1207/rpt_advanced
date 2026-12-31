use super::*;
use crate::{abi, services::HostServices};
use rpt_advanced_core::{audio::LinkAudioProducer, link::PeerInput};
use std::{collections::VecDeque, ffi::c_void, ptr, sync::Mutex};

pub(crate) enum Input {
    Text(&'static [u8]),
    Digit(u8),
    Audio(Vec<f32>),
    Concealed(Vec<f32>),
    Gap(usize),
    RadioKey,
    RadioUnkey,
}
#[derive(Default)]
pub(crate) struct State {
    pub(crate) rate: u32,
    capabilities: u32,
    protocol_local: Option<&'static str>,
    phone_call: Option<(&'static [u8; 32], u64)>,
    pub(crate) input: VecDeque<Input>,
    pub(crate) texts: Vec<Vec<u8>>,
    pub(crate) digits: Vec<u8>,
    pub(crate) audio: Vec<f32>,
    pub(crate) writes: Vec<usize>,
    pub(crate) fail_text: bool,
    pub(crate) fail_read: bool,
    remote_hangup: bool,
    asl_observation: Option<AslObservation>,
    asl_queued: VecDeque<AslObservation>,
    pub(crate) fail_ready: bool,
    pub(crate) ready_without_input: bool,
    pub(crate) fail_write: bool,
    pub(crate) fail_bind: bool,
    pub(crate) bound_radio: Option<String>,
    pub(crate) pause: Option<Arc<std::sync::Barrier>>,
    fail_owner_allocation: Option<usize>,
    pub(crate) drops: usize,
    pub(crate) async_attaches: usize,
    pub(crate) async_stops: usize,
    pub(crate) async_detaches: usize,
    pub(crate) fail_async_attach: bool,
    pub(crate) no_async_thread: bool,
    pub(crate) finish_first_step_before_registration: bool,
    pub(crate) continuous_async: bool,
    pub(crate) next_wake_pause: Option<(
        std::sync::mpsc::SyncSender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    pub(crate) observe_calls: usize,
    pub(crate) echo_observation: Option<abi::rptadv_peer_observation_v1>,
    pub(crate) fail_observe: bool,
    pub(crate) bad_observe_size: bool,
    pub(crate) bad_observe_version: bool,
    encoded_calls: usize,
    encoded_bytes: Option<usize>,
    encode_position: u64,
    pub(in crate::link) encode_unit: Option<usize>,
    encode_full: bool,
    encode_failure: bool,
    encode_pending: Vec<f32>,
    encode_tail: usize,
    tail_remaining: usize,
    tail_calls: usize,
    pub(crate) prepared: Vec<(Vec<u8>, u32)>,
    pub(in crate::link) prepared_frames: Vec<u32>,
    pub(crate) prepared_result: i32,
    pub(in crate::link) call_elapsed: u32,
    deadlines: Vec<u64>,
    source_position: u64,
    before_audio: Option<Arc<std::sync::Barrier>>,
    retire_before_audio: Option<PeerReply>,
    source_keyed: bool,
    pub(crate) source_closed: bool,
    close_after_credit: bool,
    source_finish: bool,
    source_interleave: bool,
    source_acknowledgements: usize,
    source_completions: Vec<u32>,
    pub(crate) source_credits: Vec<(u64, usize)>,
    pub(crate) retry_blocked_timed_audio: bool,
    source_text: VecDeque<(&'static [u8], &'static [u8], u32)>,
}
type Shared = Arc<Mutex<State>>;
const DEFAULT_PHONE_CALL: (&[u8; 32], u64) = (b"aabbccddeeff00112233445566778899", 2);

pub(in crate::link) fn five_tone(count: usize) -> Vec<f32> {
    (0..count)
        .map(|n| {
            let phase = n as f32 * std::f32::consts::TAU / 8000.0;
            0.25 * ((phase * 770.0).sin() + (phase * 1336.0).sin())
        })
        .collect()
}

#[test]
fn echo_source_never_detects_a_new_burst_before_the_previous_finite_token_retires() {
    check_echo_source_burst(false);
}

#[test]
fn echo_source_retries_a_new_burst_gap_after_the_previous_audio_drains() {
    check_echo_source_burst(true);
}

fn check_echo_source_burst(with_gap: bool) {
    let (io, state) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    let origin = control.bind_text_generation(42);
    let (inbound, mut consumer) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            outbound,
            dtmf_muting: true,
        })
        .ok()
        .unwrap();
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Audio(vec![0.25; 640]));
    session.step(0).unwrap();
    while control.event().is_some() {}
    let mut tone = five_tone(256);
    tone.extend_from_slice(&[0.0; 384]);
    {
        let mut state = state.lock().unwrap();
        state.source_interleave = true;
        state
            .source_text
            .push_back((b"W1XYZ-R", b"tail chat", 123456));
        if with_gap {
            state.input.push_back(Input::Gap(160));
        }
        state.input.push_back(Input::Audio(tone));
    }
    session.step(10).unwrap();
    let Some(Event::HumanText(message)) = control.event() else {
        panic!("chat must not wait for audio drain")
    };
    assert_eq!(message.origin, origin);
    assert_eq!(&*message.body, "tail chat");
    assert_eq!(state.lock().unwrap().source_acknowledgements, 0);
    if with_gap {
        assert!(matches!(
            state.lock().unwrap().input.front(),
            Some(Input::Gap(160))
        ));
    }
    assert_eq!(
        state
            .lock()
            .unwrap()
            .source_credits
            .iter()
            .map(|(_, count)| count)
            .sum::<usize>(),
        640
    );
    assert!(
        !consumer.signals().dtmf_muted(),
        "future unaccepted audio must not mute the previous burst"
    );
    assert!(
        !matches!(control.event(), Some(Event::Digit(_))),
        "unaccepted next-generation PCM must not issue a command"
    );
    let mut digits = Vec::new();
    for now in 1..30 {
        consumer.render(&mut [0.0; 960]).unwrap();
        session.step(now * 20).unwrap();
        while let Some(event) = control.event() {
            if let Event::Digit(digit) = event {
                digits.push(digit);
            }
        }
        if state.lock().unwrap().source_acknowledgements == 2 {
            break;
        }
    }
    assert_eq!(state.lock().unwrap().source_acknowledgements, 2);
    assert_eq!(digits, ['5']);
}

#[test]
fn echo_source_never_joins_detector_qualification_across_loss_or_codec_plc() {
    for concealed in [false, true] {
        let (io, state) = source_peer();
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        let (mut session, mut control) =
            PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
        let (inbound, mut consumer) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        control
            .send(Command::Redirect {
                inbound,
                ingress_graph_generation: 0,
                outbound,
                dtmf_muting: true,
            })
            .ok()
            .unwrap();
        state.lock().unwrap().input.extend([
            Input::Audio(five_tone(100)),
            if concealed {
                Input::Concealed(five_tone(160))
            } else {
                Input::Gap(160)
            },
            Input::Audio(five_tone(100)),
            Input::Audio(vec![0.0; 640]),
        ]);
        session.step(0).unwrap();
        let mut digits = Vec::new();
        while let Some(event) = control.event() {
            if let Event::Digit(digit) = event {
                digits.push(digit);
            }
        }
        assert!(
            digits.is_empty(),
            "neither 12.5-ms real fragment qualifies: {digits:?}, concealed={concealed}"
        );
        for now in 1..20 {
            consumer.render(&mut [0.0; 960]).unwrap();
            session.step(now * 20).unwrap();
            if state.lock().unwrap().source_acknowledgements == 1 {
                break;
            }
        }
    }
}

#[test]
fn echo_source_decodes_dtmf_and_retains_mute_spans_but_never_decodes_codec_plc() {
    for (muting, concealed, audible, digits) in [
        (true, false, false, 1),
        (false, false, true, 1),
        (true, true, true, 0),
    ] {
        let (io, state) = source_peer();
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        let (mut session, mut control) =
            PeerSession::prepare(io, outbound, "1000", "2000", muting).unwrap();
        let (inbound, mut consumer) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        control
            .send(Command::Redirect {
                inbound,
                ingress_graph_generation: 0,
                dtmf_muting: muting,
                outbound,
            })
            .ok()
            .unwrap();
        let tone = five_tone(640);
        state.lock().unwrap().input.extend([
            if concealed {
                Input::Concealed(tone)
            } else {
                Input::Audio(tone)
            },
            Input::Audio(vec![0.0; 640]),
        ]);
        session.step(0).unwrap();
        let signals: Vec<_> = std::iter::from_fn(|| control.event())
            .filter(|event| matches!(event, Event::Digit(_) | Event::LegacyDigitBoundary))
            .collect();
        if digits == 0 {
            assert!(signals.is_empty());
        } else {
            assert!(matches!(
                signals.as_slice(),
                [Event::Digit('5'), Event::LegacyDigitBoundary]
            ));
        }
        let mut heard = false;
        for now in 1..20 {
            let mut pcm = [0.0; 960];
            consumer.render(&mut pcm).unwrap();
            heard |= pcm.iter().any(|sample| sample.abs() > 0.05);
            session.step(now * 20).unwrap();
            if state.lock().unwrap().source_acknowledgements == 1 {
                break;
            }
        }
        assert_eq!(heard, audible, "muting={muting}, concealed={concealed}");
        assert_eq!(consumer.observe().unwrap().missing_samples, 0);
    }
}

#[test]
fn echo_source_drains_the_finite_burst_before_unkey_without_asl_signaling() {
    let (io, state) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    assert!(state.lock().unwrap().texts.is_empty());
    assert_eq!(control.bind_text_generation(7).protocol, 2);
    assert!(matches!(control.observer.policy(), InboundPolicy::Echo));
    for text in [c"!NEWKEY1!", c"literal text"] {
        control
            .send(Command::Text {
                text: text.into(),
                advisory: false,
            })
            .ok()
            .unwrap();
    }
    let (inbound, mut consumer) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: true,
            outbound,
        })
        .ok()
        .unwrap();
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Audio(vec![0.25; 640]));
    session.step(0).unwrap();
    assert_eq!(state.lock().unwrap().source_credits, [(0, 640)]);
    assert!(session.pending_input.is_none());
    assert!(consumer.signals().radio_keyed());
    assert_eq!(consumer.finite_playout(), Some(true));
    session.step(10).unwrap();
    assert_eq!(state.lock().unwrap().source_acknowledgements, 0);
    let mut heard = false;
    for _ in 0..10 {
        let mut output = [0.0; 960];
        consumer.render(&mut output).unwrap();
        heard |= output.iter().any(|sample| sample.abs() > 0.1);
        if consumer.finite_playout() == Some(false) {
            break;
        }
    }
    assert!(heard);
    assert_eq!(consumer.finite_playout(), Some(false));
    while control.event().is_some() {}
    for _ in 0..64 {
        session
            .event(ReceivedEvent::Digit('1', session.signal_receipt(0)))
            .unwrap();
    }
    session.step(20).unwrap();
    session.step(30).unwrap();
    assert!(!control.ended());
    assert_eq!(
        session.pending_remote_unkey.as_ref().map(|r| r.at),
        Some(20)
    );
    assert_eq!((0..64).filter_map(|_| control.event()).count(), 64);
    session.step(40).unwrap();
    assert!(matches!(control.event(), Some(Event::RemoteUnkey(20))));
    assert!(control.event().is_none());
    assert!(!consumer.signals().radio_keyed());
    assert_eq!(state.lock().unwrap().source_acknowledgements, 1);
    assert_eq!(
        state.lock().unwrap().texts,
        [b"literal text".to_vec()],
        "only non-protocol text may pass through"
    );
}

#[test]
fn echo_source_returns_ring_credit_without_copying_the_provider_owned_suffix() {
    let (io, state) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    let (inbound, mut consumer) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: true,
            outbound,
        })
        .ok()
        .unwrap();
    state.lock().unwrap().input.extend([
        Input::Audio(vec![0.25; 4096]),
        Input::Audio(vec![0.5; 4096]),
        Input::Gap(160),
        Input::Audio(vec![0.75; 640]),
    ]);
    session.step(0).unwrap();
    assert_eq!(
        state.lock().unwrap().source_credits,
        [(0, 4096), (4096, 2080)]
    );
    assert_eq!(state.lock().unwrap().input.len(), 3);
    assert!(
        session.pending_input.is_none(),
        "provider, not Session, owns the rejected suffix"
    );
    for now in 1..100 {
        consumer.render(&mut [0.0; 960]).unwrap();
        session.step(now * 20).unwrap();
        if state.lock().unwrap().source_acknowledgements == 1 {
            break;
        }
    }
    let state = state.lock().unwrap();
    assert!(state.input.is_empty());
    assert_eq!(state.source_position, 8992);
    assert_eq!(state.source_acknowledgements, 1);
    assert!(!consumer.signals().radio_keyed());
}

#[test]
fn echo_source_retirement_never_reports_a_cancelled_tail_as_played() {
    for (redirect, failed_status) in [(false, false), (true, false), (false, true)] {
        let (io, state) = source_peer();
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        let (mut session, mut control) =
            PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
        let (inbound, mut consumer) = if failed_status {
            crate::link::ring::tests::failed_finish_status_endpoints()
        } else {
            InboundRing::open(8000, InboundPolicy::Echo).unwrap()
        };
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        control
            .send(Command::Redirect {
                inbound,
                ingress_graph_generation: 0,
                dtmf_muting: true,
                outbound,
            })
            .ok()
            .unwrap();
        state
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.25; 640]));
        session.step(0).unwrap();
        if failed_status {
            assert!(session.source_finish.is_some());
            assert_eq!(session.step(10), Err(Error::Write));
            assert!(control.ended());
            assert!(state.lock().unwrap().source_completions.is_empty());
            continue;
        }
        assert_eq!(consumer.finite_playout(), Some(true));
        if redirect {
            let (inbound, next) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
            let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
                .unwrap()
                .into_endpoints();
            control
                .send(Command::Redirect {
                    inbound,
                    ingress_graph_generation: 0,
                    dtmf_muting: true,
                    outbound,
                })
                .ok()
                .unwrap();
            consumer = next;
        } else {
            consumer.reset().unwrap();
        }
        session.step(10).unwrap();
        assert_eq!(state.lock().unwrap().source_completions, [2]);
        assert!(!consumer.signals().radio_keyed());
        state
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.5; 640]));
        session.step(20).unwrap();
        let mut heard = false;
        for now in 2..12 {
            let mut output = [0.0; 960];
            consumer.render(&mut output).unwrap();
            heard |= output.iter().any(|sample| sample.abs() > 0.3);
            session.step(now * 20).unwrap();
            if state.lock().unwrap().source_completions.len() == 2 {
                break;
            }
        }
        assert!(heard);
        assert_eq!(state.lock().unwrap().source_completions, [2, 1]);
    }
}

#[test]
fn first_human_text_waits_for_station_binding_without_retiring_later_events() {
    let (mut session, mut control, _, _) = make_session("1000");
    assert!(control.event().is_none());
    session
        .text(b"M 4000 1000 first message".to_vec(), 0)
        .unwrap();
    assert!(control.event().is_none(), "station is not published yet");
    let first = control.bind_text_generation(42);
    let Some(Event::HumanText(message)) = control.event() else {
        panic!("missing first message after binding");
    };
    assert_eq!(message.origin, first);
    session
        .text(b"M 4000 1000 old generation".to_vec(), 0)
        .unwrap();
    control.bind_text_generation(43);
    let Some(Event::HumanText(message)) = control.event() else {
        panic!("missing queued old-generation message");
    };
    assert_eq!(message.origin, first, "reload must retain the old fence");

    let (io, state) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    let mut first = None;
    for (number, expected) in [
        (0, None),
        (123456, Some("123456")),
        (u32::MAX, Some("4294967295")),
    ] {
        state
            .lock()
            .unwrap()
            .source_text
            .push_back((b"W1XYZ-R", b"literal body", number));
        session.step(0).unwrap();
        if first.is_none() {
            assert!(control.event().is_none());
            first = Some(control.bind_text_generation(42));
        } else {
            control.bind_text_generation(43);
        }
        let Some(Event::HumanText(message)) = control.event() else {
            panic!("source chat missing")
        };
        assert_eq!(
            message.origin,
            if number == u32::MAX {
                control.bind_text_generation(43)
            } else {
                first.clone().unwrap()
            }
        );
        assert_eq!(message.source, "W1XYZ-R");
        assert_eq!(&*message.body, "literal body");
        assert!(matches!(message.audience, TextAudience::Broadcast));
        assert_eq!(
            message
                .represented_source
                .as_ref()
                .and_then(|identity| identity.node()),
            expected
        );
        if let Some(identity) = &message.represented_source {
            assert_eq!(identity.protocol(), ProtocolId::EchoLink);
        }
        assert!(state.lock().unwrap().source_credits.is_empty());
        assert!(!session.inbound.signals().radio_keyed());
    }
}

#[test]
fn text_forwarding_classification_binds_authenticated_origin_and_drops_overflow_without_hangup() {
    let (mut session, mut control, _, _) = make_session("1000");
    let origin = control.bind_text_generation(42);
    session.text(b"M 4000 0 hello world".to_vec(), 0).unwrap();
    let Some(Event::HumanText(message)) = control.event() else {
        panic!("missing human event");
    };
    assert_eq!(message.origin, origin);
    assert_eq!(message.origin.peer, "2000");
    assert_eq!(message.source, "4000");
    assert_eq!(&*message.body, "hello world");
    for _ in 0..128 {
        session.text(b"M 4000 0 human message".to_vec(), 0).unwrap();
    }
    assert!(!control.ended());
    let (_, second, _, _) = make_session("1000");
    assert_ne!(
        second.bind_text_generation(42).connection_generation,
        origin.connection_generation
    );
}

#[test]
fn human_text_send_failure_is_rate_limited_without_ending_the_audio_peer() {
    let (io, state) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    state.lock().unwrap().fail_text = true;
    crate::fixture::ERROR_LOGS.with_borrow_mut(Vec::clear);
    for now in [10, 11, 30010] {
        assert!(
            control
                .send(Command::HumanText {
                    sender: "W1XYZ".into(),
                    body: "private body".into()
                })
                .is_ok()
        );
        assert!(
            session.step(now).is_ok(),
            "chat failure cannot terminate audio"
        );
        assert!(!control.ended());
    }
    let logs = crate::fixture::ERROR_LOGS.with_borrow(|logs| logs.clone());
    assert_eq!(logs.len(), 2, "first failure and next30second window only");
    for (_, message) in logs {
        assert!(message.contains("human-text send rejected"), "{message}");
        assert!(!message.contains("private body"));
        assert!(!message.contains("W1XYZ"));
    }
    state.lock().unwrap().fail_text = false;
    control
        .send(Command::HumanText {
            sender: "W1XYZ".into(),
            body: "recovered body".into(),
        })
        .ok()
        .unwrap();
    session.step(30011).unwrap();
    assert_eq!(
        state.lock().unwrap().texts,
        [
            b"W1XYZ>private body".to_vec(),
            b"W1XYZ>private body".to_vec(),
            b"W1XYZ>private body".to_vec(),
            b"W1XYZ>recovered body".to_vec(),
        ]
    );
    assert_eq!(crate::fixture::ERROR_LOGS.with_borrow(Vec::len), 2);
    assert!(!control.ended());
    session.stop();
}

#[test]
fn peer_control_keeps_protocol_identity_reply_and_telemetry_on_its_own_source() {
    let (io, _) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
        .unwrap()
        .into_endpoints();
    let (session, control) = PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    assert!(control.can_forward_text());
    assert_eq!(control.callsign(), "W1XYZ-R");
    assert!(matches!(control.inbound_policy(), InboundPolicy::Echo));
    let signal = session.inbound.signals();
    assert_eq!(control.reply_target(), signal.reply_target());
    for allowed in [false, true] {
        control.set_telemetry_allowed(allowed);
        assert_eq!(signal.telemetry_allowed(), allowed);
    }
    control.wake().notify();
    assert!(!control.ended());
}

#[test]
fn closed_echo_source_ends_the_peer_without_acknowledging_unplayed_audio() {
    let (io, state) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, control) = PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    state.lock().unwrap().source_closed = true;
    assert!(matches!(session.step(0), Err(Error::Hangup)));
    assert!(control.ended());
    assert_eq!(state.lock().unwrap().source_acknowledgements, 0);
}

#[test]
fn closed_echo_source_plays_the_sealed_tail_before_ending_without_admitting_late_audio() {
    let (io, state) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    let (inbound, mut consumer) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: true,
            outbound,
        })
        .ok()
        .unwrap();
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Audio(vec![0.25; 640]));
    session.step(0).unwrap();
    assert!(consumer.signals().radio_keyed());
    assert_eq!(consumer.finite_playout(), Some(true));
    let accepted = consumer.signals().pcm_epoch();
    {
        let mut peer = state.lock().unwrap();
        peer.source_closed = true;
        // Should never be accepted from the peer after the terminal indication.
        peer.input.push_back(Input::Audio(vec![-0.75; 640]));
    }
    assert!(
        session.step(10).is_ok(),
        "confirmed close must leave the admitted tail in playout"
    );
    assert!(!control.ended());
    assert!(consumer.signals().radio_keyed());
    assert_eq!(consumer.signals().pcm_epoch(), accepted);
    let mut audible_tail = false;
    for _ in 0..10 {
        let mut output = [0.0; 960];
        assert!(consumer.signals().radio_keyed());
        consumer.render(&mut output).unwrap();
        audible_tail |= output.iter().any(|sample| *sample > 0.1);
        assert!(!output.iter().any(|sample| *sample < -0.3));
        if consumer.finite_playout() == Some(false) {
            break;
        }
    }
    assert!(audible_tail);
    assert_eq!(consumer.finite_playout(), Some(false));
    assert!(matches!(session.step(20), Err(Error::Hangup)));
    assert!(control.ended());
    assert_eq!(state.lock().unwrap().source_credits, [(0, 640)]);
}

#[test]
fn echo_source_distinguishes_remote_bye_from_liveness_timeout() {
    for cause in [abi::RPTADV_PEER_OBSERVATION_ECHO_REMOTE_BYE, 4] {
        let (io, state) = source_peer();
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
            .unwrap()
            .into_endpoints();
        let (mut session, control) =
            PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
        {
            let mut state = state.lock().unwrap();
            state.source_closed = true;
            state.echo_observation = Some(abi::rptadv_peer_observation_v1 {
                struct_size: std::mem::size_of::<abi::rptadv_peer_observation_v1>() as u32,
                abi_version: abi::RPTADV_PEER_OBSERVATION_ABI_VERSION,
                echo_valid: 1,
                echo_first_cause: cause,
                // SAFETY: This generated C struct contains only integer fields.
                ..unsafe { std::mem::zeroed() }
            });
        }
        assert!(session.step(0).is_err());
        assert!(control.ended());
        assert_eq!(
            control.remote_hung_up(),
            cause == abi::RPTADV_PEER_OBSERVATION_ECHO_REMOTE_BYE,
        );
    }
}

#[test]
fn command_arriving_during_a_read_gets_an_immediate_next_turn() {
    let (mut session, mut control, state, _) = timed_session();
    let pause = Arc::new(std::sync::Barrier::new(2));
    state.lock().unwrap().pause = Some(Arc::clone(&pause));
    let owner = thread::spawn(move || {
        session.step(0).unwrap();
        session
    });
    pause.wait();
    control
        .send(Command::Text {
            text: CString::new("queued during read").unwrap(),
            advisory: false,
        })
        .ok()
        .unwrap();
    pause.wait();
    let mut session = owner.join().unwrap();
    assert_eq!(state.lock().unwrap().deadlines.last(), Some(&0));
    assert!(
        !state
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text == b"queued during read")
    );
    session.step(1).unwrap();
    assert!(
        state
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text == b"queued during read")
    );
}

#[test]
fn echo_source_command_timeout_runs_while_a_bounded_read_turn_still_has_pcm() {
    let (io, state) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    state
        .lock()
        .unwrap()
        .input
        .extend([Input::Audio(five_tone(640)), Input::Audio(vec![0.0; 640])]);
    state
        .lock()
        .unwrap()
        .input
        .extend((0..130).map(|_| Input::Audio(vec![0.0])));
    session.step(0).unwrap();
    assert!(matches!(control.event(), Some(Event::Digit('5'))));
    assert!(session.inbound.signals().dtmf_muted());
    assert_eq!(state.lock().unwrap().source_position, 1342);
    session.step(3000).unwrap();
    assert!(matches!(control.event(), Some(Event::LegacyDigitBoundary)));
    assert!(control.event().is_none());
    assert!(!session.inbound.signals().dtmf_muted());
    assert_eq!(state.lock().unwrap().input.len(), 4);
    assert!(session.source_finish.is_none());
    assert!(!control.ended());
}

#[test]
fn echo_source_event_overflow_is_fatal_for_commands_but_drops_only_chat() {
    for row in 0..5 {
        let (io, state) = source_peer();
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        let (mut session, control) =
            PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
        for _ in 0..if row == 3 { 63 } else { 64 } {
            session
                .event(ReceivedEvent::Digit('1', session.signal_receipt(0)))
                .unwrap();
        }
        let input = match row {
            0 => vec![Input::Audio(five_tone(640)), Input::Audio(vec![0.0; 640])],
            1 => vec![Input::Audio(five_tone(256)), Input::Gap(160)],
            2 | 3 => vec![Input::Audio(five_tone(256))],
            _ => {
                state
                    .lock()
                    .unwrap()
                    .source_text
                    .push_back((b"W1XYZ-R", b"dropped chat", 0));
                vec![]
            }
        };
        state.lock().unwrap().input.extend(input);
        if row == 4 {
            assert_eq!(session.step(0), Ok(()));
            assert!(!control.ended());
        } else {
            assert_eq!(session.step(0), Err(Error::Write), "overflow row {row}");
            assert!(control.ended());
        }
        assert_eq!(state.lock().unwrap().source_acknowledgements, 0);
    }
}

#[test]
fn echo_source_metadata_backpressure_delays_finish_and_errors_do_not_acknowledge() {
    for fail in [false, true] {
        let (io, state) = source_peer();
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        let (mut session, mut control) =
            PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
        let (inbound, mut consumer) = crate::link::ring::tests::delayed_mute_endpoints(fail);
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        control
            .send(Command::Redirect {
                inbound,
                ingress_graph_generation: 0,
                outbound,
                dtmf_muting: true,
            })
            .ok()
            .unwrap();
        session.step(0).unwrap();
        while control.event().is_some() {}
        state
            .lock()
            .unwrap()
            .input
            .extend([Input::Audio(five_tone(256)), Input::Gap(160)]);
        if fail {
            assert_eq!(session.step(1), Err(Error::Write));
            assert!(control.ended());
            assert!(state.lock().unwrap().source_completions.is_empty());
            continue;
        }
        session.step(1).unwrap();
        assert!(
            session.source_finish.is_none(),
            "unpublished mute metadata is not finite completion"
        );
        session.step(2).unwrap();
        assert!(session.source_finish.is_some());
        let mut digits = Vec::new();
        for now in 3..30 {
            while let Some(event) = control.event() {
                if let Event::Digit(digit) = event {
                    digits.push(digit);
                }
            }
            consumer.render(&mut [0.0; 960]).unwrap();
            session.step(now * 20).unwrap();
            if state.lock().unwrap().source_acknowledgements == 1 {
                break;
            }
        }
        assert_eq!(digits, ['5']);
        assert_eq!(state.lock().unwrap().source_acknowledgements, 1);
    }
}

#[test]
fn unexpected_hangup_is_logged_once_but_requested_stop_is_not_an_error() {
    for requested in [false, true] {
        let (mut session, control, state, _) = make_async_session("1000");
        crate::fixture::ERROR_LOGS.with_borrow_mut(Vec::clear);
        if requested {
            control.stop();
        } else {
            state.lock().unwrap().fail_ready = true;
        }
        assert!(session.step(20).is_err());
        assert_eq!(
            state.lock().unwrap().observe_calls,
            1,
            "the first failing turn must preserve its protocol evidence before cleanup"
        );
        assert!(session.step(21).is_err());
        drop(session);
        let logs = crate::fixture::ERROR_LOGS.with_borrow(|logs| logs.clone());
        assert_eq!(logs.len(), usize::from(!requested), "requested={requested}");
        if !requested {
            assert_eq!(logs[0].0, 3);
            for detail in ["1000", "2000", "unexpected", "Hangup"] {
                assert!(
                    logs[0].1.contains(detail),
                    "missing {detail}: {}",
                    logs[0].1
                );
            }
        }
    }
}

#[test]
fn unexpected_owner_release_is_not_silently_treated_as_a_requested_disconnect() {
    let (session, _control, _, _) = make_session("1000");
    crate::fixture::ERROR_LOGS.with_borrow_mut(Vec::clear);
    drop(session);
    let logs = crate::fixture::ERROR_LOGS.with_borrow(|logs| logs.clone());
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].0, 3);
    assert!(logs[0].1.contains("owner"));
}

unsafe extern "C" fn bind_radio(_: *mut c_void, peer: *mut c_void, radio: *mut c_void) -> i32 {
    let mut state = unsafe { state(peer) }.lock().unwrap();
    assert!(state.texts.is_empty() && state.writes.is_empty());
    if state.fail_bind {
        -1
    } else {
        state.bound_radio = Some(unsafe { crate::fixture::radio_name(radio) });
        0
    }
}

unsafe fn state<'a>(peer: *const c_void) -> &'a Shared {
    unsafe { &*peer.cast::<Shared>() }
}
unsafe extern "C" fn rate(_: *mut c_void, peer: *const c_void) -> u32 {
    unsafe { state(peer) }.lock().unwrap().rate
}
unsafe extern "C" fn ready(_: *mut c_void, peer: *mut c_void) -> i32 {
    let mut state = unsafe { state(peer) }.lock().unwrap();
    let pause = state.pause.take();
    let fail_allocation = state.fail_owner_allocation.take();
    let result = if state.fail_ready {
        -1
    } else {
        i32::from(state.ready_without_input || !state.input.is_empty())
    };
    drop(state);
    if let Some(pause) = pause {
        pause.wait();
        pause.wait();
    }
    if let Some(bytes) = fail_allocation {
        crate::fixture::fail_next_allocation(bytes);
    }
    result
}
unsafe extern "C" fn read(
    _: *mut c_void,
    peer: *mut c_void,
    event: abi::rptadv_peer_event_v1,
    context: *mut c_void,
) -> i32 {
    let mut state = unsafe { state(peer) }.lock().unwrap();
    if state.remote_hangup {
        return abi::RPTADV_PEER_REMOTE_HANGUP;
    }
    if state.fail_read {
        return -1;
    }
    if let Some(input) = state.input.pop_front() {
        unsafe {
            match input {
                Input::Text(bytes) => {
                    event.unwrap()(context, 1, bytes.as_ptr().cast(), bytes.len())
                }
                Input::Digit(digit) => event.unwrap()(context, 2, ptr::from_ref(&digit).cast(), 1),
                Input::Audio(samples) | Input::Concealed(samples) => {
                    event.unwrap()(context, 3, samples.as_ptr().cast(), samples.len())
                }
                Input::Gap(samples) => event.unwrap()(context, 6, ptr::null(), samples),
                Input::RadioKey => event.unwrap()(context, 4, ptr::null(), 0),
                Input::RadioUnkey => event.unwrap()(context, 5, ptr::null(), 0),
            }
        }
    }
    0
}
unsafe extern "C" fn text(
    _: *mut c_void,
    peer: *mut c_void,
    bytes: *const std::ffi::c_char,
    count: usize,
) -> i32 {
    let mut state = unsafe { state(peer) }.lock().unwrap();
    state
        .texts
        .push(unsafe { std::slice::from_raw_parts(bytes.cast(), count) }.to_vec());
    if state.fail_text { -1 } else { 0 }
}
unsafe extern "C" fn digit(_: *mut c_void, peer: *mut c_void, digit: u8) -> i32 {
    unsafe { state(peer) }.lock().unwrap().digits.push(digit);
    0
}
unsafe extern "C" fn human_text(
    context: *mut c_void,
    peer: *mut c_void,
    sender: abi::rptadv_peer_bytes_v1,
    body: abi::rptadv_peer_bytes_v1,
) -> i32 {
    let mut value = unsafe { std::slice::from_raw_parts(sender.data, sender.length) }.to_vec();
    value.push(b'>');
    value.extend_from_slice(unsafe { std::slice::from_raw_parts(body.data, body.length) });
    unsafe { text(context, peer, value.as_ptr().cast(), value.len()) }
}
unsafe extern "C" fn write(
    _: *mut c_void,
    peer: *mut c_void,
    samples: *const f32,
    count: usize,
) -> i32 {
    let mut state = unsafe { state(peer) }.lock().unwrap();
    if state.fail_write {
        return -1;
    }
    state.writes.push(count);
    state
        .audio
        .extend_from_slice(unsafe { std::slice::from_raw_parts(samples, count) });
    0
}

#[test]
fn audio_burst_ends_with_exactly_one_idle_marker() {
    let (mut session, _control, state, mut output) = make_session("1000");
    assert_eq!(
        output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.25; 960]),
        0
    );

    session.step(20).unwrap();
    session.step(40).unwrap();
    session.step(60).unwrap();

    let writes = state.lock().unwrap().writes.clone();
    assert_eq!(writes, [960, 0]);
}

#[test]
fn outbound_audio_keeps_up_when_driver_wakes_one_millisecond_late() {
    for driver_interval_ms in [10, 11] {
        let (mut session, _control, _state, mut output) = make_session("1000");
        for now_ms in 0..=4_000 {
            if now_ms % 20 == 0 {
                output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.25; 960]);
            }
            if now_ms % driver_interval_ms == 0 {
                session.step(now_ms).unwrap();
            }
        }
        assert_eq!(
            output.dropped_samples(),
            0,
            "continuous 48 kHz audio overflowed with {driver_interval_ms} ms driver steps"
        );
    }
}

#[test]
fn outbound_audio_rebases_after_late_start_and_idle() {
    let (mut session, _control, state, mut output) = make_session("1000");
    assert_eq!(
        output.write(
            rpt_advanced_core::audio::AudioSpan::default(),
            &[0.25; 1920]
        ),
        0
    );
    session.step(5_000).unwrap();
    session.step(5_001).unwrap();
    assert_eq!(state.lock().unwrap().writes, [960]);

    session.step(5_020).unwrap();
    session.step(10_000).unwrap();
    assert_eq!(state.lock().unwrap().writes, [960, 960, 0]);

    assert_eq!(
        output.write(
            rpt_advanced_core::audio::AudioSpan::default(),
            &[0.25; 1920]
        ),
        0
    );
    session.step(10_001).unwrap();
    assert_eq!(state.lock().unwrap().writes, [960, 960, 0]);
    session.step(10_020).unwrap();
    session.step(10_021).unwrap();
    assert_eq!(state.lock().unwrap().writes, [960, 960, 0, 960]);
    session.step(10_040).unwrap();
    assert_eq!(state.lock().unwrap().writes, [960, 960, 0, 960, 960]);
}

#[test]
fn outbound_audio_catches_up_one_block_per_step_after_owner_stall() {
    let (mut session, _control, state, mut output) = make_session("1000");
    assert_eq!(
        output.write(
            rpt_advanced_core::audio::AudioSpan::default(),
            &[0.25; 2880]
        ),
        0
    );
    session.step(0).unwrap();
    assert_eq!(state.lock().unwrap().writes, [960]);

    session.step(100).unwrap();
    assert_eq!(state.lock().unwrap().writes, [960, 960]);
    session.step(101).unwrap();
    assert_eq!(state.lock().unwrap().writes, [960, 960, 960]);
}

#[test]
fn legacy_newkey_is_echoed_once_without_gating_audio() {
    let (mut session, _control, state, mut output) = make_session("1000");
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY!"));
    assert_eq!(
        output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.5; 960]),
        0
    );
    session.step(0).unwrap();
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY!"));
    assert_eq!(
        output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.25; 960]),
        0
    );
    session.step(20).unwrap();

    let state = state.lock().unwrap();
    assert_eq!(state.texts, [b"!NEWKEY1!".to_vec(), b"!NEWKEY!".to_vec()]);
    let mut expected_audio = vec![0.5; 960];
    expected_audio.extend(vec![0.25; 960]);
    assert_eq!(state.audio, expected_audio);
}

#[test]
fn radio_key_control_waits_for_peer_negotiation() {
    let (mut session, _control, state, _) = make_session("1000");
    session.step(0).unwrap();
    state.lock().unwrap().input.push_back(Input::RadioKey);
    session.step(1).unwrap();
    assert!(!session.inbound.signals().radio_keyed());

    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY!"));
    session.step(2).unwrap();
    state.lock().unwrap().input.push_back(Input::RadioKey);
    session.step(3).unwrap();
    assert!(session.inbound.signals().radio_keyed());
}

#[cfg(target_os = "linux")]
#[test]
fn status_keeps_an_entire_received_key_pulse_between_control_polls() {
    let (mut session, control, state, _) = make_session("1000");
    state.lock().unwrap().input.extend([
        Input::Text(b"!NEWKEY!"),
        Input::RadioKey,
        Input::RadioKey,
        Input::RadioUnkey,
    ]);
    for at in 10..14 {
        session.step(at).unwrap();
    }

    assert_eq!(control.take_receive_status_edge(), Some((11, true)));
    assert_eq!(control.take_receive_status_edge(), Some((13, false)));
    assert_eq!(control.take_receive_status_edge(), None);
    assert_eq!(control.receive_status_key(), Some(false));
    assert!(!control.receive_status_lost());
}

#[test]
fn radio_key_control_falls_back_after_two_seconds_without_newkey1() {
    let (mut session, _control, state, _) = make_session("1000");
    session.step(0).unwrap();
    state.lock().unwrap().input.push_back(Input::RadioKey);
    session.step(1).unwrap();
    assert!(!session.inbound.signals().radio_keyed());

    session.step(1_999).unwrap();
    state.lock().unwrap().input.push_back(Input::RadioKey);
    session.step(2_000).unwrap();
    assert!(session.inbound.signals().radio_keyed());
}

#[test]
fn newkey1_disables_radio_key_control_but_unkey_is_always_honored() {
    let (mut session, _control, state, _) = make_session("1000");
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY!"));
    session.step(0).unwrap();
    state.lock().unwrap().input.push_back(Input::RadioKey);
    session.step(1).unwrap();
    assert!(session.inbound.signals().radio_keyed());

    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY1!"));
    session.step(2).unwrap();
    assert!(!session.inbound.signals().radio_keyed());

    state.lock().unwrap().input.push_back(Input::RadioKey);
    session.step(3).unwrap();
    assert!(!session.inbound.signals().radio_keyed());

    state.lock().unwrap().input.push_back(Input::RadioUnkey);
    session.step(4).unwrap();
    assert!(!session.inbound.signals().radio_keyed());

    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY!"));
    session.step(5).unwrap();
    state.lock().unwrap().input.push_back(Input::RadioKey);
    session.step(6).unwrap();
    assert!(!session.inbound.signals().radio_keyed());
}

fn observed_asl_peer() -> (PeerIo, Shared) {
    unsafe extern "C" fn observe(peer: *const c_void, out: *mut AslObservation) -> i32 {
        let mut state = unsafe { state(peer) }.lock().unwrap();
        if let Some(observation) = state.asl_queued.pop_front() {
            unsafe { out.write(observation) };
            return 1;
        }
        if state.remote_hangup {
            return abi::RPTADV_PEER_REMOTE_HANGUP;
        }
        if let Some(observation) = state.asl_observation {
            unsafe { out.write(observation) };
            1
        } else {
            0
        }
    }
    make_peer_configuring_table(48000, false, false, None, false, None, |table| {
        table.asl_provider = Box::leak(Box::new(abi::rptadv_asl_provider_v2 {
            peer_radio_ingress: Some(observe),
            ..crate::fixture::asl::PROVIDER
        }));
    })
}

fn report_asl(
    state: &Shared,
    now: u64,
    release: u64,
    keyed: bool,
    through: u64,
    block: Option<(u64, u64)>,
) {
    let mut state = state.lock().unwrap();
    let (position, birth) = block.unwrap_or_default();
    state.asl_observation = Some(AslObservation {
        struct_size: size_of::<AslObservation>() as u32,
        abi_version: 1,
        now_ns: now,
        release_serial: release,
        key_serial: if keyed { release } else { u64::MAX },
        voice_serial: if keyed { release } else { u64::MAX },
        tagged_through: through,
        pcm_position: position,
        pcm_frames: if block.is_some() { 160 } else { 0 },
        pcm_born_ns: birth,
        pcm_expires: now + 200_000_000,
    });
    if block.is_some() {
        state.input.push_back(Input::Audio(vec![0.125; 160]));
    }
}

#[test]
fn authoritative_asl_owner_drains_only_admitted_pcm_and_rearms_only_bound_original() {
    let (io, state) = observed_asl_peer();
    assert!(matches!(io.asl_radio_ingress(), Ok(None)));
    report_asl(&state, 30, 0, true, 160, None);
    let mut snapshot = state.lock().unwrap().asl_observation.unwrap();
    let size = size_of::<AslObservation>() as u32;
    for (extent, version) in [(size - 1, 1), (size, 2)] {
        snapshot.struct_size = extent;
        snapshot.abi_version = version;
        state.lock().unwrap().asl_observation = Some(snapshot);
        assert!(matches!(io.asl_radio_ingress(), Err(Error::Operation)));
    }
    state.lock().unwrap().asl_observation = None;
    let (_output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    let (inbound, mut renderer) =
        InboundRing::redirected(48000, InboundPolicy::Peer, &control.reply_target()).unwrap();
    let (_output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: false,
            outbound,
        })
        .ok()
        .unwrap();

    report_asl(&state, 30, 0, true, 160, None);
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY!"));
    session.step(0).unwrap();
    assert!(session.asl_radio.enabled);
    report_asl(&state, 40, 0, true, 160, Some((0, 35)));
    session.step(1).unwrap();
    assert_eq!(session.asl_radio.deadline, 35 + ASL_SILENCE_NS);
    let prior_epoch = session.inbound.signals().receive_epoch();
    assert_eq!(prior_epoch & 1, 0);
    session.pending_input = Some(PendingInput::Audio {
        fallback_deadline: None,
        next: 0,
        len: 160,
        epoch: prior_epoch,
        asl: Some(AslPcm {
            serial: 0,
            born: 35,
            expires: 900,
        }),
    });

    // Close future intake immediately, but retain actual PCM admitted to the ring.
    report_asl(&state, 50, 1, false, 0, None);
    session.step(2).unwrap();
    assert!(session.pending_input.is_none());
    assert_eq!(
        renderer.finite_playout(),
        Some(true),
        "authoritative unkey must seal the admitted tail rather than revoking it"
    );
    assert_eq!(session.inbound.signals().receive_epoch(), prior_epoch);
    assert_eq!(session.asl_radio.deadline, 0);
    let mut audible = false;
    for _ in 0..8 {
        let mut output = [0.0; 960];
        renderer.render(&mut output).unwrap();
        audible |= output.iter().any(|sample| sample.abs() > 0.04);
        if renderer.finite_playout() == Some(false) {
            break;
        }
    }
    assert!(audible);
    assert_eq!(renderer.finite_playout(), Some(false));
    session.step(2).unwrap();
    let before = session.inbound.signals().pcm_epoch();

    // An old birth and a later PCM block beyond the ordered proof both fail.
    report_asl(&state, 70, 1, true, 320, Some((160, 45)));
    session.step(3).unwrap();
    report_asl(&state, 80, 1, true, 320, Some((320, 75)));
    session.step(4).unwrap();
    assert_eq!(session.inbound.signals().pcm_epoch(), before);
    assert_eq!(session.asl_radio.deadline, 0, "old input cannot rearm PTT");

    report_asl(&state, 90, 1, true, 480, Some((320, 85)));
    session.step(5).unwrap();
    assert_eq!(session.inbound.signals().receive_epoch() & 1, 0);
    let deadline = 85 + ASL_SILENCE_NS;
    assert_eq!(session.asl_radio.deadline, deadline);
    report_asl(&state, 100, 1, true, 640, Some((480, 85)));
    session.step(6).unwrap();
    assert_eq!(
        session.asl_radio.deadline, deadline,
        "a split is not new ingress"
    );

    report_asl(&state, deadline - 1, 1, true, 640, None);
    session.step(999).unwrap();
    assert_eq!(session.inbound.signals().receive_epoch() & 1, 0);
    report_asl(&state, deadline, 1, true, 640, None);
    session.step(1000).unwrap();
    assert_eq!(
        renderer.finite_playout(),
        Some(true),
        "quiet expiry also seals existing accepted PCM"
    );
    for _ in 0..8 {
        renderer.render(&mut [0.0; 960]).unwrap();
        if renderer.finite_playout() == Some(false) {
            break;
        }
    }
    assert_eq!(renderer.finite_playout(), Some(false));
    session.step(1000).unwrap();

    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY1!"));
    session.step(1001).unwrap();
    assert!(!session.asl_radio.enabled);
    let before_legacy = session.inbound.signals().pcm_epoch();
    report_asl(&state, deadline + 10, 2, false, 0, None);
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Audio(vec![0.125; 160]));
    session.step(1002).unwrap();
    assert!(session.inbound.signals().pcm_epoch() > before_legacy);
    assert_eq!(session.inbound.signals().receive_epoch() & 1, 0);

    state.lock().unwrap().remote_hangup = true;
    assert!(matches!(session.step(1003), Err(Error::RemoteHangup)));
    assert!(control.ended());
    assert!(session.inbound.signals().ended());
}

#[test]
fn remote_dtmf_actual_unkey_survives_event_backpressure_without_hangup() {
    let (mut session, mut control, state, _) = make_session("1000");
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY!"));
    session.step(0).unwrap();
    state.lock().unwrap().input.push_back(Input::RadioKey);
    session.step(1).unwrap();
    assert!(session.inbound.signals().radio_keyed());
    while control.event().is_some() {}
    for _ in 0..64 {
        session
            .event(ReceivedEvent::Digit('1', session.signal_receipt(0)))
            .unwrap();
    }
    state
        .lock()
        .unwrap()
        .input
        .extend([Input::RadioUnkey, Input::RadioKey]);
    session.step(2).unwrap();
    assert!(!control.ended());
    assert!(!session.inbound.signals().radio_keyed());
    session.step(3).unwrap();
    assert_eq!(session.pending_remote_unkey.as_ref().map(|r| r.at), Some(2));
    assert!(!session.inbound.signals().radio_keyed());
    assert_eq!((0..64).filter_map(|_| control.event()).count(), 64);
    session.step(4).unwrap();
    assert!(matches!(control.event(), Some(Event::RemoteUnkey(2))));
    assert!(session.inbound.signals().radio_keyed());
    assert!(control.event().is_none());
}

#[test]
fn newkey1_does_not_suppress_outbound_audio() {
    let (mut session, _control, state, mut output) = make_session("1000");
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY1!"));
    assert_eq!(
        output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.5; 960]),
        0
    );
    session.step(20).unwrap();
    assert_eq!(state.lock().unwrap().audio, vec![0.5; 960]);
}

#[test]
fn remote_control_digit_uses_the_asl_link_text_envelope() {
    let (mut session, mut control, state, _) = make_session("1000");
    control
        .send(Command::Text {
            text: c"D 2000 1000 1 5".into(),
            advisory: false,
        })
        .ok()
        .unwrap();
    control
        .send(Command::Text {
            text: c"D 2000 1000 2 6".into(),
            advisory: false,
        })
        .ok()
        .unwrap();

    session.step(20).unwrap();
    session.step(21).unwrap();

    let (text, digits) = {
        let state = state.lock().unwrap();
        (
            state
                .texts
                .iter()
                .filter(|text| text.starts_with(b"D "))
                .cloned()
                .collect::<Vec<_>>(),
            state.digits.clone(),
        )
    };
    drop(session);
    assert_eq!(
        text,
        [b"D 2000 1000 1 5".to_vec(), b"D 2000 1000 2 6".to_vec()]
    );
    assert!(digits.is_empty());
}

#[test]
fn remote_dtmf_envelopes_reach_shared_control_intact() {
    let (mut session, mut control, _, _) = make_session("1000");

    for text in [
        b"D 9999 2000 16 6",
        b"D 1000 3000 17 6",
        b"D 1000 2000 17 5",
    ] {
        session.text(text.to_vec(), 20).unwrap();
        assert!(matches!(control.event(), Some(Event::Text(bytes)) if bytes == text));
    }
    session
        .text(b"D 1000 2000 17 invalid".to_vec(), 21)
        .unwrap();
    assert!(control.event().is_none());
}

unsafe extern "C" fn destroy(_: *mut c_void, peer: *mut c_void) {
    let state = unsafe { Box::from_raw(peer.cast::<Shared>()) };
    state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .drops += 1;
}
struct AsyncRegistration {
    state: Shared,
    thread: Option<JoinHandle<i32>>,
    step: abi::rptadv_peer_step_v1,
    context: usize,
}
unsafe extern "C" fn async_attach(
    _: *mut c_void,
    peer: *mut c_void,
    step: abi::rptadv_peer_step_v1,
    step_context: *mut c_void,
    registration: *mut *mut c_void,
) -> i32 {
    let state = unsafe { state(peer) }.clone();
    if state.lock().unwrap().fail_async_attach {
        return -1;
    }
    state.lock().unwrap().async_attaches += 1;
    let address = step_context as usize;
    let worker_state = state.clone();
    let mut thread = (!state.lock().unwrap().no_async_thread).then(|| {
        thread::spawn(move || {
            loop {
                let result = unsafe { step.unwrap()(address as *mut c_void) };
                let state = worker_state.lock().unwrap();
                if result != 0 || !state.continuous_async || state.async_stops != 0 {
                    return result;
                }
                drop(state);
                thread::sleep(Duration::from_millis(1));
            }
        })
    });
    let finish_first = state.lock().unwrap().finish_first_step_before_registration;
    if finish_first
        && let Some(worker) = thread.take()
        && worker.join().is_err()
    {
        return -1;
    }
    unsafe {
        *registration = Box::into_raw(Box::new(AsyncRegistration {
            state,
            thread,
            step,
            context: address,
        }))
        .cast();
    }
    0
}
unsafe extern "C" fn async_stop(_: *mut c_void, registration: *mut c_void) {
    let registration = unsafe { &*registration.cast::<AsyncRegistration>() };
    registration.state.lock().unwrap().async_stops += 1;
}
unsafe extern "C" fn async_detach(_: *mut c_void, registration: *mut c_void) {
    let mut registration = unsafe { Box::from_raw(registration.cast::<AsyncRegistration>()) };
    if let Some(thread) = registration.thread.take() {
        thread.join().unwrap();
    }
    registration.state.lock().unwrap().async_detaches += 1;
}
unsafe extern "C" fn observe_peer(
    _: *mut c_void,
    peer: *mut c_void,
    output: *mut abi::rptadv_peer_observation_v1,
) -> i32 {
    let mut state = unsafe { state(peer) }.lock().unwrap();
    state.observe_calls += 1;
    if state.fail_observe {
        return -1;
    }
    unsafe {
        *output = abi::rptadv_peer_observation_v1 {
            struct_size: std::mem::size_of::<abi::rptadv_peer_observation_v1>() as u32,
            abi_version: abi::RPTADV_PEER_OBSERVATION_ABI_VERSION,
            jitter_queued_packets: 3,
            jitter_delay_samples: 480,
            jitter_buffered_span_samples: 640,
            jitter_duplicate_drops: 1,
            jitter_late_drops: 2,
            jitter_full_drops: 3,
            jitter_missing_samples: 160,
            jitter_insertion_samples: 80,
            jitter_skipped_samples: 40,
            jitter_limit_resets: 4,
            jitter_overload_drops: 5,
            jitter_overload_span_samples: 800,
            ingress_overflow_drops: 6,
            ingress_queued_packets: 7,
            ingress_capacity_packets: 64,
            egress_datagrams: 10,
            egress_would_block: 2,
            egress_reliable_retries: 1,
            egress_reliable_pending: 3,
            egress_reply_pending: 0,
            // This fixture's legacy observer supplies no Echo metadata.
            ..std::mem::zeroed()
        };
        if let Some(observation) = state.echo_observation {
            *output = observation;
        }
        if state.bad_observe_size {
            (*output).struct_size -= 1;
        }
        if state.bad_observe_version {
            (*output).abi_version += 1;
        }
    }
    0
}
pub(crate) fn peer(rate_hz: u32) -> (PeerIo, Shared) {
    peer_with_async(rate_hz, false)
}
pub(crate) fn peer_with_async(rate_hz: u32, async_enabled: bool) -> (PeerIo, Shared) {
    peer_with_egress(rate_hz, async_enabled, false)
}
pub(crate) fn peer_with_egress(
    rate_hz: u32,
    async_enabled: bool,
    egress: bool,
) -> (PeerIo, Shared) {
    make_peer(rate_hz, async_enabled, egress, None, true, None)
}
pub(crate) fn source_peer() -> (PeerIo, Shared) {
    source_peer_on("1000")
}
pub(crate) fn source_peer_on(local: &'static str) -> (PeerIo, Shared) {
    make_peer(8000, true, true, Some(local), true, None)
}
pub(crate) fn source_peer_with_paused_wake(local: &'static str) -> (PeerIo, Shared) {
    make_peer_configuring_table(8000, true, true, Some(local), true, None, |table| {
        table.peer_step_wake = Some(pausable_wake);
    })
}
pub(crate) fn phone_peer() -> (PeerIo, Shared) {
    phone_peer_on("1000")
}
#[cfg(target_os = "linux")]
pub(crate) fn phone_receive_status(
    control: &crate::link::private_phone::Control,
) -> Arc<super::status::ReceiveStatus> {
    Arc::clone(&control.receive_status)
}
pub(crate) fn phone_peer_on(local: &'static str) -> (PeerIo, Shared) {
    make_peer(
        8000,
        false,
        false,
        Some(local),
        false,
        Some(DEFAULT_PHONE_CALL),
    )
}
#[cfg(target_os = "linux")]
mod private_phone_fixture {
    use super::*;
    use rptadv_private_phone_host::{
        abi::rptadv_phone_provider_v2,
        calls::PrivateCall,
        frontend::{self, Frontend},
        selection::PhoneHost,
    };

    struct Fixture;
    // SAFETY: The fixture owns its fake peer separately and never adopts native call handles.
    // The native operation table provides the real monotonic reader without opening a network call.
    unsafe impl Frontend for Fixture {
        unsafe fn host<'a>(_: *mut c_void) -> Option<&'a PhoneHost> {
            None
        }
        unsafe fn call<'a>(_: *mut c_void) -> Option<&'a PrivateCall> {
            None
        }
        fn wrap(_: PrivateCall) -> *mut c_void {
            ptr::null_mut()
        }
        unsafe fn discard(_: *mut c_void) {}
    }

    unsafe extern "C" fn send_timed(
        context: *mut c_void,
        peer: *mut c_void,
        input: *const u8,
        count: usize,
        frames: u32,
        timestamp: u32,
        _: u32,
    ) -> i32 {
        // SAFETY: The fixture peer and prepared packet are the same types used by its legacy sender.
        unsafe { send_prepared(context, peer, input, count, frames, timestamp) }
    }

    pub(super) static PROVIDER: rptadv_phone_provider_v2 = rptadv_phone_provider_v2 {
        send_prepared_timed: Some(send_timed),
        ..frontend::operations::<Fixture>()
    };
}

#[cfg(target_os = "linux")]
pub(crate) const fn fixture_phone_provider()
-> &'static rptadv_private_phone_host::abi::rptadv_phone_provider_v2 {
    &private_phone_fixture::PROVIDER
}

#[cfg(target_os = "linux")]
#[path = "registration_tests.rs"]
mod registration;

#[cfg(target_os = "linux")]
pub(crate) fn private_phone_peer_on(local: &'static str) -> (PeerIo, Shared) {
    private_phone_peer_with_call(local, DEFAULT_PHONE_CALL.0, DEFAULT_PHONE_CALL.1)
}

#[cfg(target_os = "linux")]
pub(crate) fn pending_phone_answer(local: &'static str) -> Shared {
    Arc::new(Mutex::new(State {
        rate: 8000,
        capabilities: 1 | 2 | 16 | 32,
        protocol_local: Some(local),
        phone_call: Some(DEFAULT_PHONE_CALL),
        ready_without_input: true,
        ..State::default()
    }))
}

#[cfg(target_os = "linux")]
pub(crate) fn private_phone_peer_with_call(
    local: &'static str,
    call_id: &'static [u8; 32],
    call_generation: u64,
) -> (PeerIo, Shared) {
    make_peer(
        8000,
        true,
        true,
        Some(local),
        false,
        Some((call_id, call_generation)),
    )
}

#[cfg(target_os = "linux")]
#[test]
fn private_audio_digit_modes_keep_calls_on_the_private_media_path() {
    use crate::services::{PhoneDigits, SourceCompletion};

    let mut table = peer_table(true, true, true);
    table.phone_provider = ptr::from_ref(fixture_phone_provider()).cast();
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    for (flag, mode) in [
        (abi::RPTADV_PEER_PHONE_INBAND_DIGITS, PhoneDigits::InBand),
        (
            abi::RPTADV_PEER_PHONE_RECEIVE_ONLY_DIGITS,
            PhoneDigits::ReceiveOnly,
        ),
    ] {
        let state = Arc::new(Mutex::new(State {
            rate: 8000,
            capabilities: 1 | 2 | 16 | 32 | flag,
            protocol_local: Some("1000"),
            phone_call: Some(DEFAULT_PHONE_CALL),
            ..State::default()
        }));
        let handle = Box::into_raw(Box::new(Arc::clone(&state))).cast();
        let mut peer = unsafe { services.peer(handle) }.unwrap();
        assert!(peer.phone_digits() == Some(mode));
        assert_eq!(peer.send_digit('5'), Err(crate::Error::Operation));
        assert!(matches!(
            peer.read_source(SourceCompletion::Pending, |_| panic!(
                "node source callback"
            )),
            Err(crate::Error::Operation)
        ));
        assert!(state.lock().unwrap().digits.is_empty());
        drop(peer);
        assert_eq!(state.lock().unwrap().drops, 1);
    }
}

pub(crate) fn peer_without_text(rate_hz: u32) -> (PeerIo, Shared) {
    make_peer(rate_hz, false, false, None, false, None)
}
fn make_peer(
    rate_hz: u32,
    async_enabled: bool,
    egress: bool,
    protocol_local: Option<&'static str>,
    forward_text: bool,
    phone_call: Option<(&'static [u8; 32], u64)>,
) -> (PeerIo, Shared) {
    make_peer_configuring_table(
        rate_hz,
        async_enabled,
        egress,
        protocol_local,
        forward_text,
        phone_call,
        |_| {},
    )
}

fn make_peer_configuring_table(
    rate_hz: u32,
    async_enabled: bool,
    egress: bool,
    protocol_local: Option<&'static str>,
    forward_text: bool,
    phone_call: Option<(&'static [u8; 32], u64)>,
    configure: impl FnOnce(&mut abi::rptadv_host_services_v11),
) -> (PeerIo, Shared) {
    let source = phone_call.is_none() && protocol_local.is_some();
    let private_phone = phone_call.is_some() && async_enabled && egress;
    let state = Arc::new(Mutex::new(State {
        protocol_local,
        phone_call,
        rate: rate_hz,
        capabilities: if phone_call.is_some() {
            32 | if private_phone { 1 | 2 | 16 } else { 0 }
        } else if source {
            23
        } else {
            8 | (u32::from(forward_text) << 2) | u32::from(async_enabled) | (u32::from(egress) << 1)
        },
        fail_ready: source,
        ..State::default()
    }));
    let mut table = peer_table(async_enabled, egress, source || private_phone);
    #[cfg(target_os = "linux")]
    if private_phone {
        table.phone_provider = ptr::from_ref(&private_phone_fixture::PROVIDER).cast();
    }
    if source && protocol_local.is_some_and(|local| local.len() == 36) {
        table.managed_echo_provider = &crate::fixture::echo::PROVIDER;
    }
    configure(&mut table);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let handle = Box::into_raw(Box::new(state.clone())).cast();
    (unsafe { services.peer(handle) }.unwrap(), state)
}

pub(crate) fn peer_table(
    async_enabled: bool,
    egress: bool,
    source: bool,
) -> abi::rptadv_host_services_v11 {
    let mut table = unsafe { crate::fixture::host_descriptor().read() };
    table.peer_rate = Some(rate);
    table.peer_info = Some(peer_info);
    table.peer_bind_radio = Some(bind_radio);
    table.peer_ready = Some(ready);
    table.peer_read = Some(read);
    table.peer_send_text = Some(text);
    table.peer_send_human_text = Some(human_text);
    table.peer_send_digit = Some(digit);
    table.peer_write = Some(write);
    table.peer_destroy = Some(destroy);
    if async_enabled {
        table.peer_step_attach = Some(async_attach);
        table.peer_step_stop = Some(async_stop);
        table.peer_step_detach = Some(async_detach);
        table.peer_observe = Some(observe_peer);
    }
    if egress {
        table.peer_prepare_audio = Some(prepare_audio);
        table.peer_reset_encoder = Some(reset_encoder);
        table.peer_send_prepared = Some(send_prepared);
        table.peer_elapsed_ms = Some(elapsed);
        table.peer_step_wake = Some(wake_only);
        table.peer_set_deadline = Some(deadline);
    }
    if source {
        table.peer_read_source = Some(read_source);
    }
    table
}

unsafe extern "C" fn peer_info(
    context: *mut c_void,
    peer: *const c_void,
    output: *mut abi::rptadv_peer_info_v1,
) -> i32 {
    unsafe { crate::fixture::peer_info(context, peer, output) };
    let guard = unsafe { state(peer.cast_mut()) }.lock().unwrap();
    let capabilities = guard.capabilities;
    unsafe {
        (*output).capabilities = capabilities;
        if let Some((call_id, call_generation)) = guard.phone_call {
            (*output).protocol = 3;
            (*output).account_generation = 1;
            (*output).qso_generation = call_generation;
            (*output).remote = abi::rptadv_peer_bytes_v1 {
                data: call_id.as_ptr(),
                length: call_id.len(),
            };
            (*output).provider_account = abi::rptadv_peer_bytes_v1 {
                data: b"provider".as_ptr(),
                length: 8,
            };
        }
        if let Some(local) = guard.protocol_local {
            (*output).local = abi::rptadv_peer_bytes_v1 {
                data: local.as_ptr(),
                length: local.len(),
            };
        }
        if capabilities & 16 != 0 && capabilities & 32 == 0 {
            (*output).protocol = 2;
            (*output).account_generation = 1;
            (*output).qso_generation = 2;
            (*output).callsign = abi::rptadv_peer_bytes_v1 {
                data: b"W1XYZ-R".as_ptr(),
                length: 7,
            };
        }
    }
    0
}

unsafe extern "C" fn read_source(
    _: *mut c_void,
    peer: *mut c_void,
    drained: u32,
    sink: *const abi::rptadv_peer_source_sink_v1,
    text: abi::rptadv_peer_source_text_v1,
    text_context: *mut c_void,
    result: *mut abi::rptadv_peer_source_result_v1,
) -> i32 {
    let mut state = unsafe { state(peer) }.lock().unwrap();
    let sink = unsafe { &*sink };
    let result = unsafe { &mut *result };
    let private_phone = sink.digit.is_some();
    if state.source_closed {
        result.state = 3;
        return 0;
    }
    result.state = 1;
    if let Some((sender, body, represented)) = state.source_text.pop_front() {
        result.represented_node_number = represented;
        unsafe {
            text.unwrap()(
                text_context,
                abi::rptadv_peer_bytes_v1 {
                    data: sender.as_ptr(),
                    length: sender.len(),
                },
                abi::rptadv_peer_bytes_v1 {
                    data: body.as_ptr(),
                    length: body.len(),
                },
            )
        };
    }
    if drained != 0 {
        assert!(state.source_finish);
        state.source_completions.push(drained);
        state.source_acknowledgements += 1;
        state.source_finish = false;
        state.source_keyed = false;
        result.activity = 2;
        result.progress = 3;
    } else if state.source_finish && (!state.source_interleave || state.input.is_empty()) {
        result.finish_pending = 1;
        result.progress = 2;
    } else if let Some(input) = state.input.pop_front() {
        if !private_phone && !state.source_keyed {
            result.activity = 1;
            state.source_keyed = true;
        }
        let start = state.source_position;
        let concealed = matches!(&input, Input::Concealed(_));
        let (accepted, offered, remaining) = match input {
            Input::Audio(mut pcm) | Input::Concealed(mut pcm) => {
                let offered = pcm.len();
                if let Some(reply) = state.retire_before_audio.take() {
                    reply.retire();
                }
                if let Some(gate) = state.before_audio.take() {
                    gate.wait();
                    gate.wait();
                }
                let accepted = if let Some(audio) = sink.audio {
                    unsafe {
                        audio(
                            sink.context,
                            start,
                            pcm.as_ptr(),
                            offered,
                            u32::from(concealed),
                        )
                    }
                } else if let Some(audio) = sink.audio_timed {
                    let birth = abi::rptadv_source_birth_v1 {
                        struct_size: std::mem::size_of::<abi::rptadv_source_birth_v1>() as u32,
                        abi_version: 1,
                        host_clock_epoch: sink.host_clock_epoch,
                        born_ns: sink.reference_now_ns,
                    };
                    let offer = || unsafe {
                        audio(
                            sink.context,
                            start,
                            pcm.as_ptr(),
                            offered,
                            u32::from(concealed),
                            &birth,
                        )
                    };
                    let accepted = offer();
                    if accepted == 0 && std::mem::take(&mut state.retry_blocked_timed_audio) {
                        state.source_credits.push((start, accepted));
                        offer()
                    } else {
                        accepted
                    }
                } else {
                    return -1;
                };
                pcm.drain(..accepted);
                (
                    accepted,
                    offered,
                    if concealed {
                        Input::Concealed(pcm)
                    } else {
                        Input::Audio(pcm)
                    },
                )
            }
            Input::Gap(count) => {
                let accepted =
                    unsafe { sink.gap.unwrap()(sink.context, start, count as u32) } as usize;
                (accepted, count, Input::Gap(count - accepted))
            }
            _ => panic!("not a source fixture"),
        };
        state.source_position += accepted as u64;
        state.source_credits.push((start, accepted));
        if state.close_after_credit && state.input.is_empty() && accepted == offered {
            state.source_closed = true;
        }
        if accepted < offered {
            state.input.push_front(remaining);
        }
        result.progress = if accepted == offered { 1 } else { 2 };
    } else if !private_phone && state.source_keyed {
        state.source_finish = true;
        result.finish_pending = 1;
        result.progress = 2;
    }
    0
}

unsafe extern "C" fn prepare_audio(
    _: *mut c_void,
    peer: *mut c_void,
    input: *const f32,
    count: usize,
    output: *mut u8,
    capacity: usize,
    flush: u32,
    result: *mut abi::rptadv_codec_encode_result_v1,
) -> i32 {
    let mut state = unsafe { state(peer) }.lock().unwrap();
    state.encoded_calls += usize::from(count != 0);
    if state.encode_failure {
        return -1;
    }
    if state.encode_full {
        unsafe {
            *result = abi::rptadv_codec_encode_result_v1 {
                struct_size: std::mem::size_of_val(&*result) as u32,
                status: 2,
                consumed_frames: 0,
                encoded_bytes: 0,
                source_start_frames: 0,
                source_frames: 0,
                packet_frames: 0,
                required_capacity: 1,
            };
        }
        return 2;
    }
    let unit = state.encode_unit.unwrap_or(count);
    let consumed = count.min(unit.saturating_sub(state.encode_pending.len()));
    state
        .encode_pending
        .extend_from_slice(unsafe { std::slice::from_raw_parts(input, consumed) });
    let tail = flush != 0 && state.encode_pending.is_empty() && state.tail_remaining != 0;
    let ready = tail
        || !state.encode_pending.is_empty() && (state.encode_pending.len() == unit || flush != 0);
    let real = if ready { state.encode_pending.len() } else { 0 };
    let bytes = if ready {
        state.encoded_bytes.unwrap_or(real)
    } else {
        0
    };
    assert!(capacity >= bytes);
    for (input, output) in state
        .encode_pending
        .iter()
        .zip(unsafe { std::slice::from_raw_parts_mut(output, bytes) })
    {
        *output = (input * 100.0) as u8;
    }
    unsafe {
        *result = abi::rptadv_codec_encode_result_v1 {
            struct_size: std::mem::size_of_val(&*result) as u32,
            status: u32::from(!ready && flush == 0),
            consumed_frames: consumed,
            encoded_bytes: bytes,
            source_start_frames: state.encode_position,
            source_frames: real as u32,
            packet_frames: if ready { unit as u32 } else { 0 },
            required_capacity: bytes,
        };
    }
    state.encode_position += real as u64;
    if ready {
        state.encode_pending.clear();
    }
    if tail {
        state.tail_remaining -= 1;
        state.tail_calls += 1;
    }
    i32::from(!ready && flush == 0)
}
unsafe extern "C" fn reset_encoder(_: *mut c_void, peer: *mut c_void) -> i32 {
    let mut state = unsafe { state(peer) }.lock().unwrap();
    state.encode_position = 0;
    state.encode_pending.clear();
    state.tail_remaining = state.encode_tail;
    0
}
unsafe extern "C" fn send_prepared(
    _: *mut c_void,
    peer: *mut c_void,
    input: *const u8,
    count: usize,
    frames: u32,
    timestamp: u32,
) -> i32 {
    let mut state = unsafe { state(peer) }.lock().unwrap();
    state.prepared_frames.push(frames);
    state.prepared.push((
        unsafe { std::slice::from_raw_parts(input, count) }.to_vec(),
        timestamp,
    ));
    state.prepared_result
}
unsafe extern "C" fn elapsed(_: *mut c_void, peer: *mut c_void) -> u32 {
    unsafe { state(peer) }.lock().unwrap().call_elapsed
}
unsafe extern "C" fn wake_only(_: *mut c_void, _: *mut c_void) {}
unsafe extern "C" fn pausable_wake(_: *mut c_void, registration: *mut c_void) {
    // SAFETY: the wake gate retains the fixture registration until this call returns.
    let registration = unsafe { &*registration.cast::<AsyncRegistration>() };
    let pause = registration.state.lock().unwrap().next_wake_pause.take();
    if let Some((entered, release)) = pause {
        let _ = entered.send(());
        let _ = release.recv_timeout(Duration::from_secs(3));
    }
}
unsafe extern "C" fn deadline(_: *mut c_void, peer: *mut c_void, after: u64) -> i32 {
    unsafe { state(peer) }.lock().unwrap().deadlines.push(after);
    0
}
fn timed_session() -> (PeerSession, PeerControl, Shared, LinkAudioProducer) {
    let (io, state) = peer_with_egress(48000, true, true);
    state.lock().unwrap().call_elapsed = 2_000;
    let (output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (session, control) = PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    (session, control, state, output)
}

#[test]
fn outbound_codec_tail_retry_keeps_packets_and_timestamp_before_unkey() {
    let (mut session, _control, state, mut output) = timed_session();
    {
        let mut state = state.lock().unwrap();
        state.encode_unit = Some(960);
        state.encoded_bytes = Some(7);
        state.encode_tail = 2;
    }
    output.write(timed_span(0, 0), &[0.25; 960]);
    session.step(0).unwrap();
    state.lock().unwrap().prepared_result = 1;
    session.step(20).unwrap();
    session.step(21).unwrap();
    assert_eq!(state.lock().unwrap().tail_calls, 1);
    state.lock().unwrap().prepared_result = 0;
    session.step(22).unwrap();
    session.step(42).unwrap();
    session.step(62).unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.tail_calls, 2);
    assert_eq!(state.encoded_calls, 1);
    assert_eq!(state.prepared_frames, [960, 960, 960, 960, 960, 0]);
    assert_eq!(
        state
            .prepared
            .iter()
            .map(|(_, time)| *time)
            .collect::<Vec<_>>(),
        [2000, 2020, 2020, 2020, 2040, 2060]
    );
    assert!(state.prepared.last().unwrap().0.is_empty());
}

#[test]
fn prepared_link_retires_after_provider_closes_a_blocked_packet() {
    // Extended linear audio admits nonintegral codec-meter windows.
    let (io, state) = peer_with_egress(8_001, true, true);
    let (mut output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 1)
        .unwrap()
        .into_endpoints();
    let (mut session, control) = PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    let meters = control.status_meters();
    assert!(meters.mix_minus.available);
    assert_eq!(meters.codec_input.rate, 8_001);
    assert!(!meters.codec_input.available);
    state.lock().unwrap().prepared_result = 1;

    let blocked_at = (0..4)
        .find_map(|block| {
            let now = 1000 + 20 * block;
            assert_eq!(output.write(timed_span(960 * block, now), &[0.25; 960]), 0);
            session.step(now).unwrap();
            (control.snapshot().unwrap().egress.blocked == 1).then_some(now)
        })
        .expect("codec must submit a packet while the provider is blocked");
    assert!(!control.ended());
    let first = {
        let mut state = state.lock().unwrap();
        assert_eq!(state.prepared.len(), 1);
        assert!(!state.prepared[0].0.is_empty());
        state.prepared_result = -1;
        state.prepared[0].clone()
    };

    assert_eq!(session.step(blocked_at + 1), Err(Error::Write));
    assert!(control.ended());
    assert_eq!(session.step(blocked_at + 2), Err(Error::Hangup));
    let state = state.lock().unwrap();
    assert_eq!(state.prepared, [first.clone(), first]);
    assert!(state.writes.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn cancelled_phone_prompt_discards_pcm_held_only_by_the_codec() {
    use rpt_advanced_core::link::{PeerSignals, PhoneSource};

    let (mut io, state) = make_peer(
        48_000,
        true,
        true,
        Some("1000"),
        false,
        Some(DEFAULT_PHONE_CALL),
    );
    let (account, call) = io.generations();
    let source = PhoneSource::new(
        io.phone_account().unwrap().clone(),
        account,
        io.identity().call_id().unwrap(),
        call,
        1,
    )
    .unwrap();
    let reply = PeerSignals::for_phone(source.clone()).reply_target();
    let (mut output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 1)
        .unwrap()
        .into_endpoints();
    let mut outbound = Outbound::private(io.rate(), outbound, reply).unwrap();
    state.lock().unwrap().encode_unit = Some(960);
    let span = |io: &mut PeerIo, source_start| rpt_advanced_core::audio::AudioSpan {
        generation: source.call_generation(),
        stream: source.ingress(),
        source_start,
        born_ns: Some(io.private_now().unwrap()),
        ..rpt_advanced_core::audio::AudioSpan::default()
    };

    assert_eq!(output.write(span(&mut io, 0), &[0.25; 480]), 0);
    outbound.step(&mut io, 0).unwrap();
    {
        let state = state.lock().unwrap();
        assert_eq!(state.encode_pending, [0.25; 480]);
        assert!(state.prepared.is_empty());
    }
    assert!(outbound.ready_for_private_input());
    assert_eq!(outbound.private_losses(), 0);

    outbound.cancel_private_prompt(&mut io).unwrap();
    assert_eq!(outbound.private_losses(), 1);
    assert!(state.lock().unwrap().encode_pending.is_empty());

    assert_eq!(output.write(span(&mut io, 480), &[0.75; 960]), 0);
    outbound.step(&mut io, 1).unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.prepared_frames, [960]);
    assert_eq!(state.prepared.len(), 1);
    assert_eq!(state.prepared[0].0, [75; 960]);
    assert_eq!(outbound.private_losses(), 1);
}

#[test]
fn outbound_provider_encode_failure_does_not_send_untranslated_pcm() {
    let (mut session, _control, state, mut output) = timed_session();
    state.lock().unwrap().encode_failure = true;
    output.write(timed_span(0, 0), &[0.25; 960]);
    assert!(matches!(session.step(0), Err(Error::Translation)));
    let state = state.lock().unwrap();
    assert_eq!(state.encoded_calls, 1);
    assert!(state.prepared.is_empty());
}

#[test]
fn outbound_rejects_full_or_nonprogressing_encoder() {
    for full in [false, true] {
        let (mut session, _control, state, mut output) = timed_session();
        {
            let mut state = state.lock().unwrap();
            state.encode_full = full;
            state.encode_unit = Some(0);
        }
        output.write(timed_span(0, 0), &[0.25; 960]);
        assert!(matches!(session.step(0), Err(Error::Translation)));
    }
}

#[test]
fn outbound_discards_partial_pcm_after_stream_restart() {
    let (mut session, control, state, mut output) = timed_session();
    let clock = Arc::new(SourceClock::default());
    clock.restart();
    session.bind_clock(clock.clone());
    state.lock().unwrap().encode_unit = Some(1440);
    for block in 0..2 {
        output.write(timed_span(block * 960, block * 20), &[0.25; 960]);
        session.step(block * 20).unwrap();
    }
    let calls = state.lock().unwrap().encoded_calls;
    clock.restart();
    session.step(21).unwrap();
    assert_eq!(state.lock().unwrap().encoded_calls, calls);
    assert_eq!(
        control.snapshot().unwrap().egress.expired_native_samples,
        480
    );
}

#[test]
fn outbound_lower_rate_pcm_and_prepared_paths_drain_before_unkey() {
    for prepared in [false, true] {
        let (io, state) = peer_with_egress(8000, prepared, prepared);
        let (mut output, inbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        let (mut session, _control) =
            PeerSession::prepare(io, inbound, "1000", "2000", true).unwrap();
        output.write(timed_span(0, 0), &[0.25; 960]);
        for now in 0..180 {
            session.step(now).unwrap();
        }
        let state = state.lock().unwrap();
        if prepared {
            assert_eq!(state.prepared_frames.iter().sum::<u32>(), 160);
            assert!(state.prepared.last().unwrap().0.is_empty());
        } else {
            assert_eq!(state.audio.len(), 160);
            assert_eq!(state.writes.last(), Some(&0));
        }
    }
}

#[test]
fn outbound_codec_metadata_distinguishes_compressed_bytes_from_source_frames() {
    let (mut session, _control, state, mut output) = timed_session();
    state.lock().unwrap().encoded_bytes = Some(33);
    output.write(timed_span(0, 0), &[0.25; 960]);
    session.step(0).unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.prepared.len(), 1);
    assert_eq!(state.prepared[0].0.len(), 33);
    assert_eq!(state.prepared_frames, [960]);
}

#[test]
fn outbound_codec_metadata_retains_partial_input_and_need_input_without_sending_silence() {
    let (mut session, _control, state, mut output) = timed_session();
    {
        let mut state = state.lock().unwrap();
        state.encoded_bytes = Some(33);
        state.encode_unit = Some(1440);
    }
    for block in 0..3 {
        output.write(timed_span(block * 960, block * 20), &[0.25; 960]);
        session.step(block * 20).unwrap();
        if block == 0 {
            assert!(state.lock().unwrap().prepared.is_empty());
        }
        session.step(block * 20 + 1).unwrap();
    }
    let state = state.lock().unwrap();
    assert_eq!(state.prepared, [(vec![25; 33], 1980), (vec![25; 33], 2010)]);
    assert_eq!(state.encode_position, 2880);
    assert!(state.encode_pending.is_empty());
    assert_eq!(state.prepared_frames, [1440, 1440]);
}

#[test]
fn outbound_codec_metadata_uses_cumulative_fractional_packet_time_through_unkey() {
    let (mut session, _control, state, mut output) = timed_session();
    {
        let mut state = state.lock().unwrap();
        state.encoded_bytes = Some(7);
        state.encode_unit = Some(1080); // 22.5 ms at this fixture's 48 kHz.
    }
    for block in 0..225 {
        output.write(timed_span(block * 960, block * 20), &[0.25; 960]);
        session.step(block * 20).unwrap();
        session.step(block * 20 + 1).unwrap();
    }
    session.step(4520).unwrap();
    let state = state.lock().unwrap();
    let packets: Vec<_> = state
        .prepared
        .iter()
        .filter(|(bytes, _)| !bytes.is_empty())
        .collect();
    assert_eq!(packets.len(), 200);
    let origin = packets[0].1;
    for (index, (_, timestamp)) in packets.into_iter().enumerate() {
        assert_eq!(*timestamp, origin + (index * 1080 * 1000 / 48000) as u32);
    }
    assert_eq!(state.prepared.last(), Some(&(vec![], origin + 4500)));
}

#[test]
fn outbound_codec_metadata_discards_expired_partial_encoder_input() {
    let (mut session, control, state, mut output) = timed_session();
    state.lock().unwrap().encode_unit = Some(1440);
    output.write(timed_span(0, 0), &[0.25; 960]);
    session.step(0).unwrap();
    session.step(200).unwrap();
    assert!(state.lock().unwrap().prepared.is_empty());
    assert_eq!(
        control.snapshot().unwrap().egress.expired_native_samples,
        960
    );
}

#[test]
fn egress_host_contract_and_asterisk_pcm() {
    let mut table = unsafe { crate::fixture::host_descriptor().read() };
    table.peer_step_attach = Some(async_attach);
    table.peer_step_stop = Some(async_stop);
    table.peer_step_detach = Some(async_detach);
    for mask in 0..64 {
        table.peer_prepare_audio = (mask & 1 != 0).then_some(prepare_audio);
        table.peer_reset_encoder = (mask & 32 != 0).then_some(reset_encoder);
        table.peer_send_prepared = (mask & 2 != 0).then_some(send_prepared);
        table.peer_elapsed_ms = (mask & 4 != 0).then_some(elapsed);
        table.peer_step_wake = (mask & 8 != 0).then_some(wake_only);
        table.peer_set_deadline = (mask & 16 != 0).then_some(deadline);
        assert_eq!(
            unsafe { HostServices::open(&table) }.is_ok(),
            mask == 0 || mask == 63
        );
    }
    table.peer_step_attach = None;
    table.peer_step_stop = None;
    table.peer_step_detach = None;
    assert!(unsafe { HostServices::open(&table) }.is_err());
    table = unsafe { crate::fixture::host_descriptor().read() };
    // Optional protocol groups may be absent in a complete Host11 table.
    table.phone_provider = ptr::null();
    table.asl_provider = ptr::null();
    table.managed_echo_provider = ptr::null();
    let full = std::mem::size_of_val(&table);
    for length in std::mem::size_of::<u32>()..=full {
        table.struct_size = length as u32;
        let mut prefix = vec![0_u64; length.div_ceil(8)];
        unsafe {
            ptr::copy_nonoverlapping(
                ptr::from_ref(&table).cast::<u8>(),
                prefix.as_mut_ptr().cast(),
                length,
            )
        };
        assert_eq!(
            unsafe { HostServices::open(prefix.as_ptr().cast()) }.err(),
            (length != full).then_some(Error::Admission),
            "host prefix length {length}"
        );
    }
    let (mut session, _control, state, mut output) = make_session("1000");
    output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.25; 960]);
    session.step(0).unwrap();
    session.step(20).unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.writes, [960, 0]);
    assert_eq!(state.audio, vec![0.25; 960]);
    assert_eq!(state.encoded_calls, 0);
}
fn timed_span(sample: u64, born_ms: u64) -> rpt_advanced_core::audio::AudioSpan {
    rpt_advanced_core::audio::AudioSpan {
        generation: 1,
        burst: 1,
        source_start: sample,
        stream: 1,
        born_ns: Some(born_ms * 1_000_000),
    }
}

#[test]
fn egress_expiry_preserves_media_timeline() {
    let (mut session, _control, state, mut output) = timed_session();
    output.write(timed_span(48_000, 1_000), &[0.25; 960]);
    session.step(1_199).unwrap();
    assert_eq!(state.lock().unwrap().prepared, [(vec![25; 960], 1_801)]);
    output.write(timed_span(48_960, 1_000), &[0.5; 960]);
    session.step(1_200).unwrap();
    assert_eq!(
        state.lock().unwrap().encoded_calls,
        1,
        "expired PCM must not enter conversion/encoding"
    );
    output.write(timed_span(49_920, 1_040), &[0.75; 960]);
    session.step(1_239).unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.prepared.last(), Some(&(vec![75; 960], 1_841)));
    assert_eq!(state.encoded_calls, 2);
}

#[test]
fn egress_prepared_retry_encodes_once() {
    let (mut session, control, state, mut output) = timed_session();
    state.lock().unwrap().prepared_result = 1;
    output.write(timed_span(48_000, 1_000), &[0.25; 960]);
    session.step(1_000).unwrap();
    session.step(1_050).unwrap();
    state.lock().unwrap().prepared_result = 0;
    session.step(1_199).unwrap();
    assert_eq!(state.lock().unwrap().encoded_calls, 1);
    assert_eq!(
        state.lock().unwrap().prepared,
        vec![(vec![25; 960], 2_000); 3]
    );
    state.lock().unwrap().prepared_result = 1;
    output.write(timed_span(48_960, 1_200), &[0.5; 960]);
    session.step(1_200).unwrap();
    let attempts = state.lock().unwrap().prepared.clone();
    session.step(1_400).unwrap();
    assert_eq!(
        state
            .lock()
            .unwrap()
            .prepared
            .iter()
            .filter(|(bytes, _)| !bytes.is_empty())
            .cloned()
            .collect::<Vec<_>>(),
        attempts,
        "expiry is never renewed by retry"
    );
    let metrics = control.snapshot().unwrap().egress;
    assert_eq!(metrics.accepted, 1);
    assert_eq!(metrics.blocked, 3);
    assert_eq!(metrics.expired_native_samples, 960);
    assert_eq!(metrics.send_age_ms[199], 1);
    // Continuous source samples retain the earlier converter timeline, even
    // when this fixture publishes the next block with a newer wall-clock birth.
    assert_eq!(metrics.maximum_queue_age_ns, 380_000_000);
}

#[test]
fn egress_rejection_count_survives_generation_redirect() {
    let (mut session, control, _state, mut output) = timed_session();
    assert_eq!(output.write(timed_span(48_000, 1_000), &[0.25; 9601]), 1);
    session.step(1_000).unwrap();
    assert_eq!(
        control.snapshot().unwrap().egress.rejected_native_samples,
        1
    );
    let (_producer, replacement) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    session.outbound.redirect(replacement, None).unwrap();
    session.step(1_001).unwrap();
    assert_eq!(
        control.snapshot().unwrap().egress.rejected_native_samples,
        1
    );
}

#[test]
fn egress_idle_marker_retries_without_ending_or_blocking_another_peer() {
    let (mut session, control, state, mut output) = timed_session();
    state.lock().unwrap().fail_write = true; // Prepared hosts must not use legacy PCM writes.
    output.write(timed_span(48_000, 1_000), &[0.25; 960]);
    session.step(1_000).unwrap(); // Full voice committed, but the provider may still hold it.
    state.lock().unwrap().prepared_result = 1;
    session.step(1_020).unwrap();
    assert_eq!(
        state.lock().unwrap().prepared.last(),
        Some(&(vec![], 2_020))
    );
    assert_eq!(state.lock().unwrap().deadlines.last(), Some(&200_000_000));
    assert!(!control.ended());

    let (mut healthy, _healthy_control, healthy_state, mut healthy_output) = timed_session();
    healthy_output.write(timed_span(48_000, 1_020), &[0.5; 960]);
    healthy.step(1_020).unwrap();
    assert_eq!(healthy_state.lock().unwrap().prepared.len(), 1);

    session.step(1_040).unwrap();
    state.lock().unwrap().prepared_result = 0;
    session.step(1_060).unwrap();
    let attempts = state.lock().unwrap().prepared.len();
    session.step(1_080).unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.prepared.len(), attempts);
    assert_eq!(&state.prepared[1..], &vec![(vec![], 2_020); 3]);
    assert!(state.writes.is_empty());
    assert_eq!(state.encoded_calls, 1);
}

#[test]
fn egress_idle_marker_retry_expires_without_ending_the_peer() {
    let (mut session, control, state, mut output) = timed_session();
    state.lock().unwrap().fail_write = true;
    output.write(timed_span(48_000, 1_000), &[0.25; 960]);
    session.step(1_000).unwrap();
    state.lock().unwrap().prepared_result = 1;
    session.step(1_020).unwrap();
    let attempts = state.lock().unwrap().prepared.len();
    session.step(1_220).unwrap();
    session.step(1_240).unwrap();
    assert_eq!(state.lock().unwrap().prepared.len(), attempts);
    assert!(!control.ended());
}

#[test]
fn blocked_egress_preserves_ingress_commands_and_stop() {
    let (mut session, mut control, state, mut output) = timed_session();
    {
        let mut state = state.lock().unwrap();
        state.prepared_result = 1;
        state.input.push_back(Input::Gap(80));
        state.input.push_back(Input::Audio(vec![0.25; 160]));
        state.input.push_back(Input::Text(b"L T3000"));
    }
    output.write(timed_span(48_000, 1_000), &[0.25; 960]);
    control
        .send(Command::Text {
            text: c"D 2000 1000 1 1".into(),
            advisory: false,
        })
        .ok()
        .unwrap();
    session.step(1_000).unwrap();
    assert!(state.lock().unwrap().input.is_empty());
    assert!(matches!(control.event(), Some(Event::Text(bytes)) if bytes == b"L T3000"));
    assert!(
        state
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text.ends_with(b" 1"))
    );
    assert_eq!(control.snapshot().unwrap().egress.blocked, 1);
    let attempts = state.lock().unwrap().prepared.len();
    session.stop();
    assert!(session.step(1_001).is_err());
    assert_eq!(state.lock().unwrap().prepared.len(), attempts);
}

#[test]
fn egress_late_wake_keeps_absolute_cadence() {
    let (mut session, _control, state, mut output) = timed_session();
    for block in 0..3 {
        output.write(
            timed_span(48_000 + block * 960, 1_000 + block * 20),
            &[0.25; 960],
        );
    }
    for step in 1..=3 {
        session.step(1_061).unwrap();
        assert_eq!(
            state.lock().unwrap().prepared.len(),
            step,
            "one media item per owner turn"
        );
    }
    assert_eq!(
        state
            .lock()
            .unwrap()
            .prepared
            .iter()
            .map(|(_, t)| *t)
            .collect::<Vec<_>>(),
        [1939, 1959, 1979]
    );
}

#[test]
fn late_public_station_handoff_keeps_the_codec_and_fir_contiguous() {
    for (rate, unit, blocks) in [(8000, 160, 2), (16000, 320, 2), (8000, 640, 4)] {
        let tone: Vec<_> = (0..960 * blocks)
            .map(|i| 0.5 + 0.4 * (std::f32::consts::TAU * 375.0 * i as f32 / 48_000.0).sin())
            .collect();
        let run = |delay_ms: u64| {
            let (io, state) = peer_with_egress(rate, true, true);
            state.lock().unwrap().encode_unit = Some(unit);
            let (mut input, queue) = rpt_advanced_core::audio::LinkAudioQueue::new(1920, 2)
                .unwrap()
                .into_endpoints();
            let (mut session, _control) =
                PeerSession::prepare(io, queue, "1000", "2000", true).unwrap();
            let clock = Arc::new(SourceClock::new(std::time::Instant::now()));
            clock.restart();
            let stream = clock.stream();
            session.bind_clock(clock);
            for (block, pcm) in tone.chunks_exact(960).enumerate() {
                let born = 1000 + 20 * block as u64;
                if block != 0 && delay_ms != 0 {
                    // The executor sees an empty handoff before the radio callback.
                    session.step(born).unwrap();
                    if block == 1 {
                        assert!(
                            state.lock().unwrap().prepared.is_empty(),
                            "an empty handoff must not flush a partial station packet"
                        );
                    }
                }
                let mut span = timed_span(960 * block as u64, born);
                span.stream = stream;
                assert_eq!(input.write(span, pcm), 0);
                let arrival = born + if block == 0 { 0 } else { delay_ms };
                session.step(arrival).unwrap();
                session.step(arrival + 1).unwrap();
            }
            let end = 1000 + 20 * blocks as u64;
            for now in end..end + 200 {
                session.step(now).unwrap();
            }
            let state = state.lock().unwrap();
            let media = rate as usize / 50 * blocks / unit;
            assert_eq!(state.prepared.len(), media + 1);
            assert_eq!(state.prepared_frames[..media], vec![unit as u32; media]);
            assert_eq!(state.prepared_frames[media], 0);
            assert!(state.prepared[media].0.is_empty());
            let duration = (unit * 1000 / rate as usize) as u32;
            for pair in state.prepared.windows(2) {
                assert_eq!(pair[1].1.wrapping_sub(pair[0].1), duration);
            }
            state.prepared[..media]
                .iter()
                .map(|(pcm, _)| pcm.clone())
                .collect::<Vec<_>>()
        };
        let on_time = run(0);
        assert!(on_time[0].windows(2).any(|s| s[0] != s[1]));
        assert_eq!(run(3), on_time);
    }
}

#[test]
#[cfg(target_os = "linux")]
fn public_echo_route_refresh_preserves_contiguous_station_pcm() {
    use crate::fixture::station::LOCAL;
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let mut host = crate::host::tests::host();
    let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
    // Only the graph changes. The station source, Echo connection, talk and
    // isolation epoch stay live. No old queue item or blocked packet is replayed.
    let tone: Vec<_> = (0..12 * 960)
        .map(|i| 0.5 + 0.4 * (std::f32::consts::TAU * 375.0 * i as f32 / 48_000.0).sin())
        .collect();
    let run = |refresh: Option<usize>, original_burst| {
        let (io, state) = source_peer();
        state.lock().unwrap().encode_unit = Some(640);
        let queue = || {
            rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
                .unwrap()
                .into_endpoints()
        };
        let (mut output, initial) = queue();
        let (mut session, mut control) =
            PeerSession::prepare(io, initial, "1000", "2000", true).unwrap();
        let clock = Arc::new(SourceClock::default());
        clock.restart();
        session.bind_clock(Arc::clone(&clock));
        session.bind_media_isolation(Arc::new(rpt_advanced_core::link::MediaIsolation::default()));
        let connection = control.connection_generation();
        let mut readers = Vec::new();
        for (block, pcm) in tone.chunks_exact(960).enumerate() {
            let born = 1000 + block as u64 * 20;
            let redirect = (block == 0 || refresh == Some(block)).then(|| {
                let previous = control.reply_target();
                let (inbound, reader) =
                    InboundRing::redirected(8000, control.inbound_policy(), &previous).unwrap();
                readers.push(reader);
                let expected = inbound.observer();
                let (next, outbound) = queue();
                output = next;
                let graph = readers.len() as u64;
                control.bind_text_generation(graph);
                assert!(
                    control
                        .send_for_station(
                            Command::Redirect {
                                inbound,
                                outbound,
                                ingress_graph_generation: graph,
                                dtmf_muting: true,
                            },
                            Some(&owner)
                        )
                        .is_ok()
                );
                (previous, expected)
            });
            let mut span = timed_span(block as u64 * 960, born);
            span.stream = clock.stream();
            span.generation = readers.len() as u64;
            // A fresh LinkAudio starts its own destination burst count at one.
            span.burst = if readers.len() == 1 {
                original_burst
            } else {
                1
            };
            assert_eq!(output.write(span, pcm), 0);
            state.lock().unwrap().call_elapsed = born as u32;
            session.step(born).unwrap();
            session.step(born + 1).unwrap();
            if let Some((previous, expected)) = redirect {
                assert!(
                    matches!(control.event(), Some(Event::Redirected(ack)) if ack.same_generation(&expected))
                );
                assert!(previous.ended() && !control.reply_target().ended());
                assert_eq!(control.connection_generation(), connection);
            }
        }
        for now in 1240..1440 {
            session.step(now).unwrap();
        }
        let stats = control.snapshot().unwrap().egress;
        assert_eq!(stats.blocked, 0);
        assert_eq!(stats.expired_native_samples, 0);
        assert_eq!(stats.rejected_native_samples, 0);
        let state = state.lock().unwrap();
        assert_eq!(
            state.prepared_frames,
            [640, 640, 640, 0],
            "refresh {refresh:?}"
        );
        state.prepared.clone()
    };

    // The fixture reports 640 packet frames even for a short, padded flush.
    // Each retained byte represents one real codec-rate input sample.
    let reference = run(None, 1);
    let layout = |packets: &[(Vec<u8>, u32)]| {
        packets
            .iter()
            .map(|(bytes, time)| (bytes.len(), time.wrapping_sub(packets[0].1)))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        layout(&reference),
        [(640, 0), (640, 80), (640, 160), (0, 240)]
    );
    // Exercise each 20 ms handoff phase after the first complete 80 ms packet.
    for cut in 5..=8 {
        let actual = run(Some(cut), 1);
        assert_eq!(
            layout(&actual),
            layout(&reference),
            "refresh after block {cut}"
        );
        assert!(
            actual == reference,
            "changed PCM or clock after block {cut}"
        );
        assert!(
            run(Some(cut), 2) == reference,
            "second talk changed after block {cut}"
        );
    }
}

#[test]
fn egress_fir_output_keeps_sample_time_across_small_partitions_and_a_gap() {
    let (io, state) = peer_with_egress(8000, true, true);
    state.lock().unwrap().call_elapsed = 2000;
    let (mut output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, _control) = PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    let mut position = 48_000;
    for count in [1, 2, 17, 600, 1, 1, 1, 337] {
        let mut span = timed_span(position, 1_000);
        span.born_ns = Some(1_000_000_000 + (position - 48_000) * 1_000_000_000 / 48_000);
        output.write(span, &vec![0.25; count]);
        session.step(1_020).unwrap();
        position += count as u64;
    }
    output.write(timed_span(48_960, 1_020), &[0.25; 960]);
    session.step(1_040).unwrap();
    let mut generated = 0;
    for (bytes, timestamp) in &state.lock().unwrap().prepared {
        assert_eq!(*timestamp, 1980 + generated * 1000 / 8000);
        generated += bytes.len() as u32;
    }
    output.write(timed_span(49_920, 1_040), &[0.75; 960]);
    session.step(1_240).unwrap();
    let before = state.lock().unwrap().encoded_calls;
    let mut fresh = timed_span(60_000, 1_250);
    fresh.burst += 1;
    output.write(fresh, &[0.0; 960]);
    session.step(1_260).unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.encoded_calls, before + 1);
    let last = state.prepared.last().unwrap();
    assert_eq!(last.1, 2230, "discarded samples remain a source-time gap");
    assert!(
        last.0.iter().all(|sample| *sample == 0),
        "no old FIR history crosses the gap"
    );
}

#[test]
fn egress_fractional_fir_phase_keeps_retained_audio_age_across_clock_remap() {
    let (io, state) = peer_with_egress(16000, true, true);
    let (mut output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, control) = PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    // The real adapter preserves fractional phase through reset. These complete
    // bursts leave the third burst's output behind its input at sample 622.
    for burst in 0..3 {
        let base_ms = 1000 + burst * 1000;
        let mut consumed = 0;
        for (index, count) in [1, 2, 17, 600, 1, 1, 1, 337]
            .into_iter()
            .chain(std::iter::repeat_n(1, 960))
            .chain(std::iter::repeat_n(960, 10))
            .enumerate()
        {
            let remap_ns = if burst == 2 && index >= 6 {
                100_000_000
            } else {
                0
            };
            let born_ns = base_ms * 1_000_000 + consumed * 1_000_000_000 / 48_000 + remap_ns;
            let mut span = timed_span(base_ms * 48 + consumed, base_ms);
            span.burst = burst + 1;
            span.born_ns = Some(born_ns);
            output.write(span, &vec![0.25; count]);
            session.step(born_ns.div_ceil(1_000_000)).unwrap();
            consumed += count as u64;
        }
    }
    assert!(state.lock().unwrap().encoded_calls > 0);
    assert_eq!(
        control.snapshot().unwrap().egress.send_age_ms[100],
        1,
        "the first output after the remap still contains 100 ms-old FIR audio"
    );
}

#[test]
fn egress_clock_remap_does_not_renew_hidden_fir_history() {
    let (io, state) = peer_with_egress(8000, true, true);
    let (mut output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, _control) = PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    output.write(timed_span(48_000, 1_000), &[0.9; 600]);
    session.step(1_000).unwrap();
    output.write(timed_span(48_600, 1_300), &[0.0; 960]);
    session.step(1_300).unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.prepared.len(), 2);
    assert!(
        state.prepared[1].0.iter().all(|sample| *sample == 0),
        "old filter history must expire with its own source span"
    );
}

#[test]
fn egress_discontinuities_reset_filter_history_without_splicing_old_audio() {
    for boundary in ["stream", "generation", "burst", "position"] {
        let (io, state) = peer_with_egress(8000, true, true);
        state.lock().unwrap().call_elapsed = 2000;
        let (mut output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        let (mut session, _control) =
            PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
        output.write(timed_span(48_000, 1_000), &[0.9; 960]);
        session.step(1_000).unwrap();
        let mut next = timed_span(48_960, 1_020);
        match boundary {
            "stream" => next.stream += 1,
            "generation" => next.generation += 1,
            "burst" => next.burst += 1,
            _ => next.source_start += 960,
        }
        output.write(next, &[0.0; 960]);
        session.step(1_020).unwrap();
        let state = state.lock().unwrap();
        assert_eq!(state.prepared.len(), 2, "{boundary}");
        assert!(
            state.prepared[1].0.iter().all(|sample| *sample == 0),
            "{boundary}"
        );
        assert_eq!(
            state.prepared[1].1,
            match boundary {
                "stream" => 2000,
                "position" => 2040,
                _ => 2020,
            }
        );
    }
}

#[test]
fn egress_unmapped_backlog_expires_one_span_per_turn_without_encoding() {
    let (mut session, control, state, mut output) = timed_session();
    let mut span = timed_span(48_000, 1_000);
    span.born_ns = None;
    output.write(span, &[0.25; 960]);
    span.source_start += 960;
    output.write(span, &[0.5; 960]);
    session.step(1_000).unwrap();
    assert_eq!(state.lock().unwrap().deadlines.last(), Some(&0));
    assert_eq!(
        control.snapshot().unwrap().egress.expired_native_samples,
        960
    );
    session.step(1_000).unwrap();
    assert_eq!(
        control.snapshot().unwrap().egress.expired_native_samples,
        1920
    );
    assert!(state.lock().unwrap().prepared.is_empty());
}

#[test]
fn egress_reopen_rejects_queued_old_stream_before_encoding() {
    let (mut session, control, state, mut output) = timed_session();
    let clock = Arc::new(SourceClock::default());
    clock.restart();
    session.bind_clock(Arc::clone(&clock));
    output.write(timed_span(48_000, 1_000), &[0.25; 960]);
    clock.restart();
    session.step(1_000).unwrap();
    assert!(state.lock().unwrap().prepared.is_empty());
    assert_eq!(
        control.snapshot().unwrap().egress.expired_native_samples,
        960
    );
}

#[test]
fn egress_idle_async_session_parks_after_negotiation() {
    let (mut session, _control, state, _) = timed_session();
    session.async_epoch = Some(Instant::now());
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY!"));
    session.step(0).unwrap();
    assert_eq!(state.lock().unwrap().deadlines.last(), Some(&u64::MAX));
}

#[test]
fn egress_future_reopen_and_redirect_discard_uncommitted_media() {
    let (mut session, mut control, state, mut output) = timed_session();
    let clock = Arc::new(SourceClock::default());
    clock.restart();
    session.bind_clock(clock.clone());
    output.write(timed_span(48_000, 1_000), &[0.25; 960]);
    session.step(900).unwrap();
    assert_eq!(state.lock().unwrap().encoded_calls, 0);
    assert_eq!(state.lock().unwrap().deadlines.last(), Some(&100_000_000));
    state.lock().unwrap().prepared_result = 1;
    session.step(1_000).unwrap();
    clock.restart();
    session.step(1_010).unwrap();
    assert_eq!(
        state.lock().unwrap().prepared.len(),
        1,
        "old stream cannot retry after reopen"
    );
    let mut span = timed_span(48_960, 1_020);
    span.stream = clock.stream();
    output.write(span, &[0.5; 960]);
    session.step(1_020).unwrap();
    let (mut replacement, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (inbound, _) = InboundRing::open(48000, InboundPolicy::Peer).unwrap();
    assert!(
        control
            .send(Command::Redirect {
                inbound,
                ingress_graph_generation: 0,
                dtmf_muting: true,
                outbound
            })
            .is_ok()
    );
    span.generation += 1;
    span.source_start += 960;
    span.born_ns = Some(1_040_000_000);
    replacement.write(span, &[0.75; 960]);
    state.lock().unwrap().prepared_result = 0;
    session.step(1_040).unwrap();
    let sent = state.lock().unwrap().prepared.clone();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2], (vec![75; 960], 2_020));
    // A live station clock allows one additional native handoff interval.
    session.step(1_060).unwrap();
    assert_eq!(state.lock().unwrap().prepared, sent);
    session.step(1_080).unwrap();
    assert_eq!(
        state.lock().unwrap().prepared.last(),
        Some(&(vec![], 2_040))
    );
}

#[test]
fn egress_future_span_does_not_hold_an_ended_burst_keyed() {
    let (mut session, _control, state, mut output) = timed_session();
    output.write(timed_span(48_000, 1_000), &[0.25; 960]);
    session.step(1_000).unwrap();
    let mut next = timed_span(52_800, 1_100);
    next.burst = 2;
    output.write(next, &[0.5; 960]);
    session.step(1_020).unwrap();
    assert_eq!(
        state.lock().unwrap().prepared.last(),
        Some(&(vec![], 2_020)),
        "future media cannot extend the current key"
    );
    assert_eq!(state.lock().unwrap().prepared.len(), 2);
    session.step(1_100).unwrap();
    assert_eq!(state.lock().unwrap().prepared.len(), 3);
}
fn make_async_session(local: &str) -> (PeerSession, PeerControl, Shared, LinkAudioProducer) {
    let (io, state) = peer_with_async(48000, true);
    let (output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (session, control) = PeerSession::prepare(io, outbound, local, "2000", true).unwrap();
    (session, control, state, output)
}
fn make_session(local: &str) -> (PeerSession, PeerControl, Shared, LinkAudioProducer) {
    let (io, state) = peer(48000);
    let (output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (session, control) = PeerSession::prepare(io, outbound, local, "2000", true).unwrap();
    (session, control, state, output)
}

#[test]
fn shared_peer_io_stop_signals_active_session_before_drop() {
    let (session, control, state, _output) = make_session("1000");
    let pause = Arc::new(std::sync::Barrier::new(2));
    state.lock().unwrap().pause = Some(pause.clone());
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    worker.attach(session).ok().unwrap();

    // The real I/O owner has moved this session into its active vector and is
    // inside its first step. Keep it there until shutdown has been published.
    pause.wait();
    let owner = control.owner_thread();
    let stopped_before_shutdown = control.stop.load(Ordering::Acquire);
    worker.stop.store(true, Ordering::Release);
    pause.wait();
    worker.stop();

    assert!(owner.is_some());
    assert!(!stopped_before_shutdown);
    assert!(control.stop.load(Ordering::Acquire));
    assert!(control.snapshot().unwrap().ended);
    assert_eq!(state.lock().unwrap().drops, 1);
}

#[test]
fn idle_peer_io_worker_does_not_start_a_poll_thread() {
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    assert!(worker.thread.is_none());
    worker.stop();
}

#[test]
fn synchronous_owner_retires_a_failed_peer_and_rejects_attach_after_stop() {
    let (session, control, state, _) = make_session("1000");
    state.lock().unwrap().fail_ready = true;
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    worker.attach(session).ok().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while state.lock().unwrap().drops == 0 {
        assert!(Instant::now() < deadline, "failed peer was not reclaimed");
        thread::yield_now();
    }
    assert!(control.ended());
    assert_eq!(state.lock().unwrap().drops, 1);
    worker.stop();
    let (session, _control, state, _) = make_session("1000");
    let rejected = worker
        .attach(session)
        .expect_err("stopped owner must reject");
    assert_eq!(state.lock().unwrap().drops, 0);
    drop(rejected);
    assert_eq!(state.lock().unwrap().drops, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn stopped_worker_releases_an_unattached_private_call_once() {
    use rpt_advanced_core::link::{PeerSignals, PhoneSource};

    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    worker.stop();
    let (io, provider) = private_phone_peer_on("1000");
    let (account_generation, call_generation) = io.generations();
    let source = PhoneSource::new(
        io.phone_account().unwrap().clone(),
        account_generation,
        io.identity().call_id().unwrap(),
        call_generation,
        1,
    )
    .unwrap();
    let reply = PeerSignals::for_outgoing_phone(source).reply_target();
    assert!(matches!(
        worker.attach_private(io, reply, 2),
        Err(Error::Thread)
    ));
    assert!(worker.async_peers.is_empty());
    let provider = provider.lock().unwrap();
    assert_eq!(
        (
            provider.async_attaches,
            provider.async_detaches,
            provider.drops
        ),
        (0, 0, 1)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn unsupported_private_phone_rate_releases_the_provider_before_worker_attach() {
    use rpt_advanced_core::link::{PeerSignals, PhoneSource};

    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    // This rate is usable by the general PCM converter, but not by phone tone detection.
    let (io, provider) = make_peer(
        44_100,
        true,
        true,
        Some("1000"),
        false,
        Some(DEFAULT_PHONE_CALL),
    );
    let (account_generation, call_generation) = io.generations();
    let source = PhoneSource::new(
        io.phone_account().unwrap().clone(),
        account_generation,
        io.identity().call_id().unwrap(),
        call_generation,
        1,
    )
    .unwrap();
    let reply = PeerSignals::for_outgoing_phone(source).reply_target();
    assert!(matches!(
        worker.attach_private(io, reply, 2),
        Err(Error::UnsupportedFormat)
    ));
    assert!(worker.thread.is_none());
    assert!(worker.async_peers.is_empty());
    let provider = provider.lock().unwrap();
    assert_eq!(provider.drops, 1);
    assert_eq!(provider.async_attaches, 0);
    assert_eq!(provider.async_stops, 0);
    assert_eq!(provider.async_detaches, 0);
    assert!(provider.prepared.is_empty());
}

#[test]
fn late_remote_hangup_preserves_the_local_stop_reason() {
    let (session, control, _, _) = make_session("1000");
    session.stop();
    session.fail("late arrival", Error::RemoteHangup);
    assert!(control.ended());
    assert!(!control.remote_hung_up());
}

#[test]
fn disconnected_async_peer_is_reaped_before_the_worker_stops() {
    let (session, control, state, _) = make_async_session("1000");
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    worker.attach(session).ok().unwrap();
    let (healthy, _control, healthy_state, _output) = make_async_session("1001");
    worker.attach(healthy).ok().unwrap();
    control.stop();
    worker.reap();
    assert_eq!(worker.async_peers.len(), 1);
    worker.reap();
    {
        let alive = healthy_state.lock().unwrap();
        assert_eq!(
            (alive.async_stops, alive.async_detaches, alive.drops),
            (0, 0, 0)
        );
    }
    {
        let state = state.lock().unwrap();
        assert_eq!(
            (state.async_stops, state.async_detaches, state.drops),
            (1, 1, 1)
        );
    }
    worker.stop();
    assert_eq!(state.lock().unwrap().drops, 1);
    let other = healthy_state.lock().unwrap();
    assert_eq!(
        (other.async_stops, other.async_detaches, other.drops),
        (1, 1, 1)
    );
}

#[test]
fn egress_retirement_waits_for_an_admitted_wake_before_detaching() {
    struct WakeBarrier {
        entered: std::sync::Barrier,
        release: std::sync::Barrier,
    }
    unsafe extern "C" fn wake(context: *mut c_void, _: *mut c_void) {
        let barrier = unsafe { &*context.cast::<WakeBarrier>() };
        barrier.entered.wait();
        barrier.release.wait();
    }
    let barrier = Arc::new(WakeBarrier {
        entered: std::sync::Barrier::new(2),
        release: std::sync::Barrier::new(2),
    });
    let (session, control, state, _) = make_async_session("1000");
    state.lock().unwrap().no_async_thread = true;
    let token = session.wake.clone();
    unsafe {
        token.attach(
            wake,
            Arc::as_ptr(&barrier).cast_mut().cast(),
            ptr::null_mut(),
        )
    };
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    assert!(worker.attach(session).is_ok());
    let notifier = token.clone();
    let notifying = thread::spawn(move || notifier.notify());
    barrier.entered.wait();
    token.close();
    control.stop();
    worker.reap();
    assert_eq!(worker.async_peers.len(), 1);
    assert_eq!(state.lock().unwrap().async_detaches, 0);
    let (done, completed) = std::sync::mpsc::channel();
    let stopping = thread::spawn(move || {
        worker.stop();
        done.send(()).unwrap();
    });
    let limit = Instant::now() + Duration::from_secs(3);
    while state.lock().unwrap().async_stops == 0 {
        assert!(Instant::now() < limit);
        thread::yield_now();
    }
    let waiting = completed.recv_timeout(Duration::from_millis(20));
    let dropped_early = state.lock().unwrap().drops;
    barrier.release.wait();
    notifying.join().unwrap();
    stopping.join().unwrap();
    assert!(matches!(
        waiting,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(dropped_early, 0);
    assert_eq!(state.lock().unwrap().async_detaches, 1);
    assert_eq!(state.lock().unwrap().drops, 1);
}

#[test]
fn async_peer_drains_ready_gap_audio_and_control_in_one_bounded_turn() {
    let (mut session, mut control, state, _) = make_async_session("1000");
    {
        let mut state = state.lock().unwrap();
        state.input.push_back(Input::Gap(80));
        state.input.push_back(Input::Audio(vec![0.25; 160]));
        state.input.push_back(Input::Text(b"L T3000"));
    }
    session.step(0).unwrap();
    assert!(state.lock().unwrap().input.is_empty());
    assert!(matches!(control.event(), Some(Event::Text(bytes)) if bytes == b"L T3000"));
}

#[test]
fn peer_observation_is_copied_for_control_without_a_second_peer_borrow() {
    let (mut session, control, state, _) = make_async_session("1000");
    assert!(control.snapshot().unwrap().peer.is_none());
    session.step(0).unwrap();
    let observation = control.snapshot().unwrap().peer.unwrap();
    assert_eq!(observation.jitter_delay_samples, 480);
    assert_eq!(observation.jitter_missing_samples, 160);
    assert_eq!(observation.jitter_overload_span_samples, 800);
    assert_eq!(observation.ingress_queued_packets, 7);
    assert_eq!(observation.egress_datagrams, 10);
    assert_eq!(observation.egress_would_block, 2);
    assert_eq!(observation.egress_reliable_retries, 1);
    assert_eq!(observation.egress_reliable_pending, 3);
    assert_eq!(state.lock().unwrap().observe_calls, 1);
    state.lock().unwrap().fail_observe = true;
    session.step(20).unwrap();
    assert_eq!(
        control
            .snapshot()
            .unwrap()
            .peer
            .unwrap()
            .jitter_delay_samples,
        480
    );
    assert_eq!(state.lock().unwrap().observe_calls, 2);
    state.lock().unwrap().fail_observe = false;
    state.lock().unwrap().bad_observe_size = true;
    session.step(40).unwrap();
    assert_eq!(
        control
            .snapshot()
            .unwrap()
            .peer
            .unwrap()
            .jitter_delay_samples,
        480
    );
    state.lock().unwrap().bad_observe_size = false;
    state.lock().unwrap().bad_observe_version = true;
    session.step(60).unwrap();
    assert_eq!(
        control
            .snapshot()
            .unwrap()
            .peer
            .unwrap()
            .jitter_delay_samples,
        480
    );
    assert_eq!(state.lock().unwrap().observe_calls, 4);
}

#[test]
fn async_peer_step_is_serial_and_detaches_before_handle_drop() {
    let (session, control, state, _output) = make_async_session("1000");
    let pause = Arc::new(std::sync::Barrier::new(2));
    state.lock().unwrap().pause = Some(pause.clone());
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    worker.attach(session).ok().unwrap();
    worker.reap();
    assert_eq!(worker.async_peers.len(), 1);
    pause.wait();
    if worker.thread.is_some() {
        pause.wait();
        worker.stop();
        panic!("async peer used the synchronous polling thread");
    }
    assert!(worker.thread.is_none());
    assert_eq!(state.lock().unwrap().async_attaches, 1);
    let release_state = state.clone();
    let release = thread::spawn(move || {
        for _ in 0..1000 {
            if release_state.lock().unwrap().async_stops != 0 {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(release_state.lock().unwrap().drops, 0);
        pause.wait();
    });
    worker.stop();
    release.join().unwrap();
    assert!(control.snapshot().unwrap().ended);
    let state = state.lock().unwrap();
    assert_eq!(
        (state.async_stops, state.async_detaches, state.drops),
        (1, 1, 1)
    );
}

#[test]
fn retained_step_rejects_missing_context_and_unregistered_epoch() {
    assert_eq!(unsafe { retained_step(ptr::null_mut()) }, -1);
    let (mut session, control, _state, _) = make_async_session("1000");
    assert_eq!(
        unsafe { retained_step(ptr::from_mut(&mut session).cast()) },
        -1
    );
    assert!(control.snapshot().unwrap().ended);
}

#[test]
fn egress_retained_step_reports_io_failure_and_ends_the_session() {
    let (mut session, control, state, _) = make_async_session("1000");
    session.async_epoch = Some(Instant::now());
    state.lock().unwrap().fail_read = true;
    state.lock().unwrap().input.push_back(Input::RadioKey);
    assert_eq!(
        unsafe { retained_step(ptr::from_mut(&mut session).cast()) },
        -1
    );
    assert!(control.snapshot().unwrap().ended);
}

#[test]
fn admitted_owner_panic_ends_ingress_and_logs_once_before_detach() {
    let (session, control, state, _) = make_async_session("1000");
    state.lock().unwrap().no_async_thread = true;
    // Poison the existing test-only owner probe so Rust unwinds inside the
    // registered callback, without unwinding through a host C function.
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _owner = session.owner_thread.lock().unwrap();
            panic!("injected peer owner panic");
        }))
        .is_err()
    );
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    assert!(worker.attach(session).is_ok());
    let registration = unsafe {
        &*worker.async_peers[0]
            .registration
            .as_ptr()
            .cast::<AsyncRegistration>()
    };
    crate::fixture::ERROR_LOGS.with_borrow_mut(Vec::clear);
    for _ in 0..2 {
        assert_eq!(
            unsafe { registration.step.unwrap()(registration.context as *mut c_void) },
            -1
        );
    }
    assert!(control.ended());
    assert!(control.observer.signals().ended());
    assert_eq!(state.lock().unwrap().drops, 0);
    worker.reap();
    assert!(worker.async_peers.is_empty());
    worker.stop();
    let state = state.lock().unwrap();
    assert_eq!(
        (
            state.async_attaches,
            state.async_stops,
            state.async_detaches,
            state.drops
        ),
        (1, 1, 1, 1)
    );
    let logs = crate::fixture::ERROR_LOGS.with_borrow(|logs| logs.clone());
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].0, 3);
    for detail in ["1000", "2000", "owner panic", "Thread"] {
        assert!(
            logs[0].1.contains(detail),
            "missing {detail}: {}",
            logs[0].1
        );
    }
}

#[test]
fn spurious_ready_without_an_event_yields_the_peer_turn() {
    let (mut session, _control, state, _) = make_session("1000");
    state.lock().unwrap().ready_without_input = true;
    session.step(0).unwrap();
    assert!(state.lock().unwrap().input.is_empty());
}

#[test]
fn failed_async_attach_never_retains_session_context() {
    let (session, _control, state, _) = make_async_session("1000");
    state.lock().unwrap().fail_async_attach = true;
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    let session = worker.attach(session).expect_err("host rejected attach");
    assert_eq!(state.lock().unwrap().async_attaches, 0);
    drop(session);
    assert_eq!(state.lock().unwrap().drops, 1);
    worker.stop();
}

#[test]
fn finished_synchronous_owner_rejects_a_new_session_without_consuming_it() {
    let (session, _control, state, _) = make_session("1000");
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    let finished = thread::spawn(|| {});
    while !finished.is_finished() {
        thread::yield_now();
    }
    worker.thread = Some(finished);
    let session = worker.attach(session).expect_err("owner already finished");
    drop(session);
    assert_eq!(state.lock().unwrap().drops, 1);
    worker.stop();
}

#[test]
fn egress_admission_above_1024() {
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    let mut owners = Vec::new();
    for number in 0..2000 {
        let (session, control, state, output) = make_async_session("1000");
        state.lock().unwrap().no_async_thread = true;
        assert!(worker.attach(session).is_ok(), "admission {number}");
        owners.push((control, state, output));
    }
    assert!(worker.thread.is_none());
    assert_eq!(worker.async_peers.len(), 2000);
    owners[1000].0.stop();
    worker.reap();
    assert_eq!(worker.async_peers.len(), 1999);
    assert_eq!(owners[1000].1.lock().unwrap().async_detaches, 1);
    let (session, control, state, _output) = make_async_session("1000");
    state.lock().unwrap().no_async_thread = true;
    assert!(worker.attach(session).is_ok());
    assert_eq!(worker.async_peers.len(), 2000);
    drop(control);
    worker.stop();
    assert!(
        owners
            .iter()
            .all(|(_, state, _)| state.lock().unwrap().drops == 1)
    );
}

#[test]
fn egress_admission_failure_keeps_existing_peers() {
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    let (existing, existing_control, existing_state, _existing_output) = make_async_session("1000");
    existing_state.lock().unwrap().no_async_thread = true;
    assert!(worker.attach(existing).is_ok());
    worker.async_peers.shrink_to_fit();
    let mut probe = Vec::<usize>::with_capacity(1);
    probe.push(0);
    probe.try_reserve(1).unwrap();
    let bytes = probe.capacity() * std::mem::size_of::<AsyncPeer>();
    for reserve_failure in [true, false] {
        let (session, _control, state, _output) = make_async_session("1000");
        {
            let mut state = state.lock().unwrap();
            state.no_async_thread = true;
            state.fail_async_attach = !reserve_failure;
        }
        let rejected = if reserve_failure {
            crate::fixture::fail_allocation(bytes, || worker.attach(session))
        } else {
            worker.attach(session)
        };
        drop(rejected.expect_err("new admission must fail"));
        assert_eq!(worker.async_peers.len(), 1);
        assert_eq!(state.lock().unwrap().async_attaches, 0);
        assert_eq!(state.lock().unwrap().drops, 1);
        assert!(!existing_control.snapshot().unwrap().ended);
    }
    worker.stop();
    assert_eq!(existing_state.lock().unwrap().async_detaches, 1);
}

#[test]
fn egress_sync_allocation_failure_ends_only_the_new_admission() {
    // Measure the standard Vec growth allocation without depending on its
    // implementation's minimum capacity. Box pointers have usize's layout.
    let mut probe = Vec::<usize>::new();
    probe.try_reserve(1).unwrap();
    let capacity = probe.capacity();
    probe.resize(capacity, 0);
    probe.try_reserve(1).unwrap();
    let failure_bytes = probe.capacity() * std::mem::size_of::<Box<PeerSession>>();
    let (first, first_control, first_state, _first_output) = make_session("1000");
    let pause = Arc::new(std::sync::Barrier::new(2));
    {
        let mut state = first_state.lock().unwrap();
        state.pause = Some(Arc::clone(&pause));
        state.fail_owner_allocation = Some(failure_bytes);
    }
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    assert!(worker.attach(first).is_ok());
    pause.wait();
    let mut admitted = Vec::new();
    for _ in 1..=capacity {
        let (session, control, state, output) = make_session("1000");
        assert!(worker.attach(session).is_ok());
        admitted.push((control, state, output));
    }
    pause.wait();
    let limit = Instant::now() + Duration::from_secs(3);
    while admitted.last().unwrap().1.lock().unwrap().drops == 0 {
        assert!(Instant::now() < limit, "failed admission was not released");
        thread::yield_now();
    }
    assert!(!first_control.ended());
    assert!(
        admitted[..capacity - 1]
            .iter()
            .all(|(control, _, _)| !control.ended())
    );
    assert!(admitted.last().unwrap().0.ended());
    worker.stop();
    assert_eq!(first_state.lock().unwrap().drops, 1);
    assert!(
        admitted
            .iter()
            .all(|(_, state, _)| state.lock().unwrap().drops == 1)
    );
}

#[test]
fn missing_sync_queue_and_spawn_failure_return_unconsumed_sessions() {
    let (session, _control, state, _) = make_session("1000");
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    drop(worker.incoming.take());
    let session = worker.attach(session).expect_err("sync queue missing");
    drop(session);
    assert_eq!(state.lock().unwrap().drops, 1);
    worker.stop();

    let (session, _control, state, _) = make_session("1000");
    let mut worker = PeerIoWorker::start(Instant::now()).unwrap();
    worker.fail_next_spawn = true;
    let session = worker.attach(session).expect_err("spawn failed");
    assert!(worker.stop.load(Ordering::Acquire));
    assert!(worker.thread.is_none());
    drop(session);
    assert_eq!(state.lock().unwrap().drops, 1);
    worker.stop();
}

#[test]
fn peer_meter_pcm_keeps_the_installed_graph_until_redirect() {
    let (mut session, mut control, state, _) = make_session("1000");
    let endpoints = || {
        let (inbound, input) = InboundRing::open(48_000, InboundPolicy::Peer).unwrap();
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
            .unwrap()
            .into_endpoints();
        (inbound, input, outbound)
    };
    let offer = |at, session: &mut PeerSession| {
        state
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.25; 2_400]));
        session.step(at).unwrap();
    };
    assert_eq!(control.status_meters().ingress_graph_generation, None);
    control.bind_text_generation(92);
    let (inbound, _input, outbound) = endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 92,
            outbound,
            dtmf_muting: false,
        })
        .ok()
        .unwrap();
    offer(50, &mut session);
    let installed = control.status_meters();
    assert_eq!(installed.ingress_graph_generation, Some(92));
    let first = installed.decoded.measurement.unwrap();
    assert_eq!(first.graph_generation, 92);

    control.bind_text_generation(7);
    offer(100, &mut session);
    let pending = control.status_meters();
    assert_eq!(pending.ingress_graph_generation, Some(92));
    let still_installed = pending.decoded.measurement.unwrap();
    assert_eq!(still_installed.graph_generation, 92);
    assert_eq!(still_installed.valid_samples, 4_800);

    let (inbound, _input, outbound) = endpoints();
    control
        .send(Command::Redirect {
            inbound,
            outbound,
            ingress_graph_generation: 7,
            dtmf_muting: false,
        })
        .ok()
        .unwrap();
    session.step(101).unwrap();
    let warming = control.status_meters();
    assert_eq!(warming.ingress_graph_generation, Some(7));
    assert!(
        warming
            .decoded
            .measurement
            .is_none_or(|reading| reading.graph_generation != 7)
    );
    offer(150, &mut session);
    let first = control.status_meters().decoded.measurement.unwrap();
    assert_eq!(first.graph_generation, 7);
    assert_eq!(first.valid_samples, 2_400);
}

#[test]
fn serial_reader_routes_protocol_digits_audio_and_exact_redirect_ack() {
    let (mut session, mut control, state, mut output) = make_session("1000");
    assert_eq!(state.lock().unwrap().texts, [b"!NEWKEY1!".to_vec()]);
    for bytes in [
        &b"bad"[..],
        b"!NEWKEY1!",
        b"!IAXKEY!",
        b"L T3000",
        b"K? * 3000 0 0",
    ] {
        state.lock().unwrap().input.push_back(Input::Text(bytes));
        session.step(0).unwrap();
    }
    assert!(
        state
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text == b"!IAXKEY! 1 1 0 0")
    );
    assert!(matches!(control.event(), Some(Event::Text(text)) if text == b"L T3000"));
    assert!(matches!(control.event(), Some(Event::Text(text)) if text == b"K? * 3000 0 0"));
    assert!(control.event().is_none());
    control
        .send(Command::Text {
            text: c"D 2000 1000 1 5".into(),
            advisory: false,
        })
        .ok()
        .unwrap();
    control
        .send(Command::Text {
            text: c"L 0".into(),
            advisory: false,
        })
        .ok()
        .unwrap();
    assert_eq!(
        output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.25; 960]),
        0
    );
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Audio(vec![0.5; 4000]));
    session.step(20).unwrap();
    assert!(state.lock().unwrap().digits.is_empty());
    assert!(
        state
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text == b"D 2000 1000 1 5")
    );
    assert_eq!(state.lock().unwrap().audio, vec![0.25; 960]);
    assert!(control.snapshot().unwrap().ring.available_samples > 0);

    state.lock().unwrap().input.push_back(Input::Digit(b'6'));
    session.step(21).unwrap();
    assert!(matches!(control.event(), Some(Event::Digit('6'))));
    session.step(3021).unwrap();
    assert!(matches!(control.event(), Some(Event::LegacyDigitBoundary)));
    let old = control.observer.clone();
    let (inbound, input) = InboundRing::open(48000, InboundPolicy::Peer).unwrap();
    let observer = inbound.observer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
        .unwrap()
        .into_endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: true,
            outbound,
        })
        .ok()
        .unwrap();
    session.step(3022).unwrap();
    assert!(old.signals().ended());
    // Control may inspect status before consuming the redirect acknowledgment.
    // Retiring the old audio generation must not end the live connection.
    assert!(!control.snapshot().unwrap().ended);
    assert!(!control.ended());
    assert!(
        matches!(control.event(), Some(Event::Redirected(ack)) if ack.same_generation(&observer))
    );
    assert!(!control.snapshot().unwrap().ended);
    assert!(!control.ended());
    assert!(!input.signals().ended());
    control.stop();
    assert!(control.ended());
    assert_eq!(session.step(3023), Err(Error::Hangup));
    assert!(input.signals().ended());
    drop(session);
    assert_eq!(state.lock().unwrap().drops, 1);
}

#[test]
fn oversized_peer_audio_is_rejected_before_touching_the_ring() {
    let (mut session, control, state, _) = make_session("1000");
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Audio(vec![0.25; MAX_PEER_INPUT_SAMPLES + 1]));
    assert!(matches!(session.step(0), Err(Error::InvalidFrame)));
    assert!(control.snapshot().unwrap().ended);
    assert!(session.pending_input.is_none());
}

#[test]
fn failed_or_overreported_ring_admission_ends_audio_and_gap_ingress() {
    for gap in [false, true] {
        for overreported in [false, true] {
            let (mut session, mut control, state, _) = make_session("1000");
            let (inbound, _consumer) =
                crate::link::ring::tests::invalid_ingress_endpoints(gap, overreported);
            control
                .send(Command::Redirect {
                    inbound,
                    ingress_graph_generation: 0,
                    dtmf_muting: true,
                    outbound: rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
                        .unwrap()
                        .into_endpoints()
                        .1,
                })
                .ok()
                .unwrap();
            session.step(0).unwrap();
            state.lock().unwrap().input.push_back(if gap {
                Input::Gap(8)
            } else {
                Input::Audio(vec![0.25; 8])
            });
            assert!(matches!(session.step(1), Err(Error::Write)));
            assert!(session.inbound.signals().ended());
        }
    }
}

#[test]
fn echo_source_ring_rejection_ends_receive_without_source_credit() {
    let (io, provider) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    let (inbound, mut consumer) = crate::link::ring::tests::refused_tagged_ingress_endpoints();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
        .unwrap()
        .into_endpoints();
    assert!(
        control
            .send(Command::Redirect {
                inbound,
                ingress_graph_generation: 0,
                outbound,
                dtmf_muting: false,
            })
            .is_ok()
    );
    session.step(0).unwrap();
    provider
        .lock()
        .unwrap()
        .input
        .push_back(Input::Audio(vec![0.25; 160]));

    assert_eq!(session.step(20), Err(Error::Write));
    assert_eq!(provider.lock().unwrap().source_credits, [(0, 0)]);
    assert!(consumer.signals().ended());
    assert!(!consumer.signals().radio_keyed());
    let mut samples = [1.0; 960];
    assert_eq!(consumer.render(&mut samples), Ok(0));
    assert_eq!(samples, [0.0; 960]);
}

#[test]
fn pending_gap_rejects_a_ring_that_overreports_its_next_acceptance() {
    let (mut session, mut control, state, _) = make_session("1000");
    let (inbound, _consumer) = crate::link::ring::tests::pending_overreported_gap_endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: true,
            outbound: rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
                .unwrap()
                .into_endpoints()
                .1,
        })
        .ok()
        .unwrap();
    session.step(0).unwrap();
    state.lock().unwrap().input.push_back(Input::Gap(8));
    session.step(1).unwrap();
    assert!(matches!(session.pending_input, Some(PendingInput::Gap(8))));
    assert!(matches!(session.step(2), Err(Error::Write)));
    assert!(session.inbound.signals().ended());
}

#[test]
fn counted_gap_is_staged_before_following_peer_events_when_ring_is_full() {
    let (mut session, mut control, state, _) = make_session("1000");
    let (inbound, mut consumer) = InboundRing::open(48000, InboundPolicy::Peer).unwrap();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: true,
            outbound: rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
                .unwrap()
                .into_endpoints()
                .1,
        })
        .ok()
        .unwrap();
    session.step(0).unwrap();
    for _ in 0..4 {
        state
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.25; 4096]));
    }
    state.lock().unwrap().input.push_back(Input::Gap(4096));
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Audio(vec![0.5; 64]));
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"L T3000"));
    for now in 1..=4 {
        session.step(now).unwrap();
    }
    session.step(5).unwrap();
    assert_eq!(consumer.observe().unwrap().available_samples, 16576);
    assert_eq!(state.lock().unwrap().input.len(), 2);
    session.step(6).unwrap();
    assert_eq!(state.lock().unwrap().input.len(), 2);
    let mut output = [0.0; 4096];
    assert_eq!(consumer.render(&mut output), Ok(3916));
    session.step(7).unwrap();
    session.step(8).unwrap();
    assert_eq!(consumer.render(&mut output), Ok(4096));
    for now in 9..=12 {
        session.step(now).unwrap();
    }
    assert!(state.lock().unwrap().input.is_empty());
    assert!(matches!(control.event(), Some(Event::Redirected(_))));
    assert!(matches!(control.event(), Some(Event::Text(bytes)) if bytes == b"L T3000"));
}

#[test]
fn partial_pcm_is_staged_before_a_following_counted_gap() {
    let (mut session, mut control, state, _) = make_session("1000");
    let (inbound, mut consumer) = InboundRing::open(48000, InboundPolicy::Peer).unwrap();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: true,
            outbound: rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
                .unwrap()
                .into_endpoints()
                .1,
        })
        .ok()
        .unwrap();
    session.step(0).unwrap();
    for _ in 0..4 {
        state
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.25; 4096]));
    }
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Audio(vec![0.5; 256]));
    state.lock().unwrap().input.push_back(Input::Gap(64));
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"L T3000"));
    for now in 1..=5 {
        session.step(now).unwrap();
    }
    assert_eq!(consumer.observe().unwrap().available_samples, 16576);
    assert_eq!(state.lock().unwrap().input.len(), 2);
    session.step(6).unwrap();
    assert_eq!(state.lock().unwrap().input.len(), 2);
    let mut output = [0.0; 4096];
    assert_eq!(consumer.render(&mut output), Ok(3916));
    for now in 7..=10 {
        session.step(now).unwrap();
    }
    assert!(state.lock().unwrap().input.is_empty());
    assert!(matches!(control.event(), Some(Event::Redirected(_))));
    assert!(matches!(control.event(), Some(Event::Text(bytes)) if bytes == b"L T3000"));
}

#[test]
fn keyed_source_accepts_only_current_active_query_and_retains_last_selection() {
    let (mut session, mut control, state, _) = make_session("1000");
    session.text(b"K 1000 3000 1 0".to_vec(), 0).unwrap();
    session.inbound.signals().set_active(true);
    // A response before the reader observes the new activity epoch is advisory only.
    session.text(b"K 1000 3000 1 0".to_vec(), 0).unwrap();
    session.step(10).unwrap();
    assert!(
        state
            .lock()
            .unwrap()
            .texts
            .iter()
            .any(|text| text == b"K? * 1000 0 0")
    );
    session.text(b"K 9999 3000 1 0".to_vec(), 0).unwrap();
    session.text(b"K 1000 3000 1 0".to_vec(), 0).unwrap();
    session.text(b"K 1000 4000 1 0".to_vec(), 0).unwrap();
    assert_eq!(
        control.snapshot().unwrap().selected_source.as_deref(),
        Some("3000")
    );
    session.inbound.signals().set_active(false);
    session.step(11).unwrap();
    assert_eq!(
        control.snapshot().unwrap().selected_source.as_deref(),
        Some("3000")
    );
    while control.event().is_some() {}

    state.lock().unwrap().fail_text = true;
    session.inbound.signals().set_active(true);
    session.step(12).unwrap();
    assert!(session.query_epoch.is_none());
    session.text(b"K 1000 4000 1 0".to_vec(), 0).unwrap();
    assert!(control.snapshot().unwrap().selected_source.is_none());
    let (mut local, _local_control, local_state, _) = make_session("usb/test");
    local.inbound.signals().set_active(true);
    local.step(0).unwrap();
    assert_eq!(local_state.lock().unwrap().texts.len(), 1);
}

#[test]
fn fatal_io_and_full_events_end_ingress_but_advisory_failure_does_not() {
    for failure in [
        "ready",
        "read",
        "write",
        "text",
        "disconnect",
        "hangup",
        "events",
    ] {
        let (mut session, mut control, state, mut output) = make_session("1000");
        match failure {
            "ready" => state.lock().unwrap().fail_ready = true,
            "read" => {
                let mut state = state.lock().unwrap();
                state.fail_read = true;
                state.input.push_back(Input::Digit(b'1'));
            }
            "write" => {
                state.lock().unwrap().fail_write = true;
                assert_eq!(
                    output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.1; 960]),
                    0
                );
            }
            "text" => {
                state.lock().unwrap().fail_text = true;
                control
                    .send(Command::Text {
                        text: c"K? * 1000 0 0".into(),
                        advisory: true,
                    })
                    .ok()
                    .unwrap();
                session.step(0).unwrap();
                control
                    .send(Command::Text {
                        text: c"L 0".into(),
                        advisory: false,
                    })
                    .ok()
                    .unwrap();
            }
            "disconnect" => state
                .lock()
                .unwrap()
                .input
                .push_back(Input::Text(b"!!DISCONNECT!!")),
            "hangup" => {
                let mut state = state.lock().unwrap();
                state.remote_hangup = true;
                state.ready_without_input = true;
            }
            "events" => {
                for _ in 0..64 {
                    session
                        .event(ReceivedEvent::Digit('1', session.signal_receipt(0)))
                        .unwrap();
                }
                state.lock().unwrap().input.push_back(Input::Digit(b'2'));
            }
            _ => unreachable!(),
        }
        assert!(session.step(20).is_err(), "{failure}");
        assert!(control.snapshot().unwrap().ended, "{failure}");
        assert_eq!(
            control.remote_hung_up(),
            matches!(failure, "disconnect" | "hangup"),
            "{failure}",
        );
    }
    let (mut session, mut control, _, _) = make_session("1000");
    for _ in 0..64 {
        control
            .send(Command::Text {
                text: c"D 2000 1000 1 1".into(),
                advisory: false,
            })
            .ok()
            .unwrap();
    }
    assert!(matches!(
        control.send(Command::Text {
            text: c"D 2000 1000 1 2".into(),
            advisory: false
        }),
        Err(command) if matches!(*command, Command::Text { .. })
    ));
    session.step(0).unwrap();
    assert!(!control.snapshot().unwrap().ended);
    control.stop();
    assert!(control.snapshot().unwrap().ended);
}

#[test]
fn preparation_rejects_invalid_identity_rate_and_negotiation_without_leaking_peer() {
    let (phone, state) = phone_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
        .unwrap()
        .into_endpoints();
    assert!(matches!(
        PeerSession::prepare(phone, outbound, "1000", "2000", true),
        Err(Error::Admission)
    ));
    let state = state.lock().unwrap();
    assert_eq!(state.drops, 1);
    assert!(state.texts.is_empty());
    assert!(state.bound_radio.is_none());
    drop(state);
    for (local, remote, rate, fail) in [
        ("1000", "invalid", 48000, false),
        ("", "2000", 48000, false),
        ("a\0b", "2000", 48000, false),
        ("1000", "2000", 0, false),
        ("1000", "2000", 48000, true),
    ] {
        let (io, state) = peer(rate);
        state.lock().unwrap().fail_text = fail;
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
            .unwrap()
            .into_endpoints();
        assert!(PeerSession::prepare(io, outbound, local, remote, true).is_err());
        assert_eq!(state.lock().unwrap().drops, 1);
    }
    let (io, state) = make_peer(16000, true, true, Some("1000"), true, None);
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
        .unwrap()
        .into_endpoints();
    assert!(matches!(
        PeerSession::prepare(io, outbound, "1000", "2000", true),
        Err(Error::UnsupportedFormat)
    ));
    assert_eq!(state.lock().unwrap().drops, 1);
}

#[test]
fn unkey_between_query_capture_and_send_cancels_the_advisory_request() {
    let (mut session, _control, state, _) = make_session("1000");
    let edge = session.inbound.signals().set_active(true);
    let epoch = session.peer.activity(true, 0).unwrap();
    session.inbound.signals().set_active(false);
    session.query(edge, epoch).unwrap();
    assert!(session.query_epoch.is_none());
    assert_eq!(state.lock().unwrap().texts, [b"!NEWKEY1!".to_vec()]);
}

#[test]
fn sub_codec_frame_does_not_send_empty_conversion_output() {
    let (io, state) = peer(8000);
    let (mut output, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, _control) = PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    assert_eq!(
        output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.5]),
        0
    );
    session.step(0).unwrap();
    // A warmed converter may emit immediately or retain sub-frame input. Neither
    // case may create an empty network write; filter latency is not an ABI contract.
    let writes = state.lock().unwrap().writes.clone();
    assert!(writes.iter().all(|count| *count > 0));
    assert_eq!(
        output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.5]),
        0
    );
    session.step(20).unwrap();
    let writes = state.lock().unwrap().writes.clone();
    assert!(writes.iter().all(|count| *count > 0));
    assert_eq!(
        output.write(rpt_advanced_core::audio::AudioSpan::default(), &[0.5; 960]),
        0
    );
    session.step(40).unwrap();
    let writes = state.lock().unwrap().writes.clone();
    assert!(!writes.is_empty());
    assert!(writes.iter().all(|count| *count > 0));
}

#[test]
fn registered_ordinary_resident_pcm_pending_suffix_and_first_signal_lose_muted_epoch() {
    crate::host::tests::with_ingress_mute(|signals, host, port, clock, _| {
        let (io, state) = peer(48000);
        let output = || {
            rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
                .unwrap()
                .into_endpoints()
                .1
        };
        let (mut session, mut control) =
            PeerSession::prepare(io, output(), "1000", "2000", false).unwrap();
        let (input, mut ring) =
            InboundRing::redirected(48000, InboundPolicy::Peer, &signals.reply_target()).unwrap();
        control
            .send(Command::Redirect {
                inbound: input,
                outbound: output(),
                dtmf_muting: false,
                ingress_graph_generation: 1,
            })
            .ok()
            .unwrap();
        session.step(1).unwrap();
        state.lock().unwrap().input.push_back(Input::Digit(b'5'));
        session.step(2).unwrap();
        for n in 3..24 {
            state
                .lock()
                .unwrap()
                .input
                .push_back(Input::Audio(vec![0.625; 4096]));
            session.step(n).unwrap();
            if session.pending_input.is_some() {
                break;
            }
        }
        assert!(matches!(
            session.pending_input,
            Some(PendingInput::Audio { .. })
        ));
        assert!(ring.available() > 0);
        let action = rpt_advanced_core::command_language::prepare_runtime_action(
            &serde_json::json!({"action":"rx_mute_toggle","target":"peer","parameter":"2000"}),
        )
        .unwrap();
        host.runtime
            .management_action(port, "mgr", &action, clock)
            .unwrap();
        state
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.; 960]));
        session.step(25).unwrap();
        assert!(
            session.pending_input.is_some(),
            "the native FIFO still owns its space"
        );
        for _ in 0..10 {
            assert_eq!(ring.render(&mut [0.; 960]).unwrap(), 0);
            session.step(25).unwrap();
            if session.pending_input.is_none() && state.lock().unwrap().input.is_empty() {
                break;
            }
        }
        assert!(session.pending_input.is_none() && state.lock().unwrap().input.is_empty());
        host.runtime
            .management_action(port, "mgr", &action, clock)
            .unwrap();
        let stamped = std::iter::from_fn(|| control.received_event())
            .find_map(|e| match e {
                ReceivedEvent::Digit('5', r) => Some(r),
                _ => None,
            })
            .unwrap();
        assert_eq!(stamped.at, 2);
        assert!(stamped.regeneration.is_some_and(|r| !r.current()));
        assert!(!session.inbound.signals().radio_keyed());
        let mut pcm = [9.; 960];
        for _ in 0..20 {
            assert_eq!(
                ring.render(&mut pcm).unwrap(),
                0,
                "stale samples supply no receive/key evidence"
            );
            assert_eq!(pcm, [0.; 960]);
        }
        for n in 0..8 {
            state
                .lock()
                .unwrap()
                .input
                .push_back(Input::Audio(vec![0.25; 2048]));
            session.step(26 + n).unwrap();
        }
        assert!(
            (0..12).any(|_| ring.render(&mut pcm).unwrap() > 0 && pcm.iter().any(|v| *v > 0.1))
        );
        assert!(!session.inbound.signals().ended());
        session.stop();
    });
}

fn round2_echo(
    signals: &rpt_advanced_core::link::PeerSignals,
) -> (
    PeerSession,
    PeerControl,
    crate::link::ring::InboundConsumer,
    Shared,
) {
    let (io, state) = source_peer();
    let output = || {
        rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints()
            .1
    };
    let (mut session, mut control) =
        PeerSession::prepare(io, output(), "1000", "2000", false).unwrap();
    let (inbound, consumer) =
        InboundRing::redirected(8000, InboundPolicy::Echo, &signals.reply_target()).unwrap();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: false,
            outbound: output(),
        })
        .ok()
        .unwrap();
    session.step(0).unwrap();
    (session, control, consumer, state)
}

#[test]
fn round2_echo_muted_tagged_prefix_and_zero_credit_keep_call_and_digits_live() {
    crate::host::tests::with_ingress_mute(|signals, host, port, clock, _| {
        let (mut s, mut control, mut ring, state) = round2_echo(signals);
        let action = rpt_advanced_core::command_language::prepare_runtime_action(
            &serde_json::json!({"action":"rx_mute_toggle","target":"peer","parameter":"2000"}),
        )
        .unwrap();
        host.runtime
            .management_action(port, "mgr", &action, clock)
            .unwrap();
        ring.render(&mut [0.; 960]).unwrap();
        state.lock().unwrap().input.extend([
            Input::Audio(vec![0.25; 4096]),
            Input::Audio(vec![0.5; 4096]),
            Input::Audio(five_tone(640)),
            Input::Audio(vec![0.; 640]),
        ]);
        s.step(1).unwrap();
        assert_eq!(
            state.lock().unwrap().source_credits,
            [(0, 4096), (4096, 2080)]
        );
        s.step(2).unwrap();
        assert_eq!(
            state.lock().unwrap().source_credits.last(),
            Some(&(6176, 0))
        );
        for now in 3..140 {
            let mut pcm = [9.; 960];
            assert_eq!(ring.render(&mut pcm).unwrap(), 0);
            assert_eq!(pcm, [0.; 960]);
            s.step(now).unwrap();
            if state.lock().unwrap().source_acknowledgements == 1 {
                break;
            }
        }
        {
            let state = state.lock().unwrap();
            assert_eq!(state.source_acknowledgements, 1);
            let mut next = 0;
            for &(start, n) in &state.source_credits {
                assert_eq!(start, next);
                next += n as u64;
            }
            assert_eq!(next, 9472);
        }
        assert!(std::iter::from_fn(|| control.event()).any(|e| matches!(e, Event::Digit('5'))));
        assert!(!control.ended());
        host.runtime
            .management_action(port, "mgr", &action, clock)
            .unwrap();
        state
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.3; 1600]));
        s.step(150).unwrap();
        assert!((0..32).any(|_| {
            let mut pcm = [0.; 960];
            ring.render(&mut pcm).unwrap() > 0 && pcm.iter().any(|v| *v > 0.1)
        }));
        s.stop();
    });
}

#[test]
fn round2_echo_unmute_during_provider_delivery_cannot_reauthorize_old_pcm() {
    crate::host::tests::with_ingress_mute(|signals, host, port, clock, _| {
        let (mut s, _control, mut ring, state) = round2_echo(signals);
        let action = rpt_advanced_core::command_language::prepare_runtime_action(
            &serde_json::json!({"action":"rx_mute_toggle","target":"peer","parameter":"2000"}),
        )
        .unwrap();
        host.runtime
            .management_action(port, "mgr", &action, clock)
            .unwrap();
        ring.render(&mut [0.; 960]).unwrap();
        let gate = Arc::new(std::sync::Barrier::new(2));
        {
            let mut state = state.lock().unwrap();
            state.before_audio = Some(gate.clone());
            state.input.push_back(Input::Audio(vec![0.7; 1600]));
        }
        std::thread::scope(|scope| {
            let io = scope.spawn(|| s.step(2));
            gate.wait();
            host.runtime
                .management_action(port, "mgr", &action, clock)
                .unwrap();
            ring.render(&mut [0.; 960]).unwrap();
            gate.wait();
            io.join().unwrap().unwrap();
        });
        assert!(ring.signals().radio_keyed());
        assert!(
            !ring
                .signals()
                .output_radio_keyed(ring.signals().receive_epoch()),
            "the old finite burst cannot key on its delayed acknowledgement"
        );
        for now in 3..48 {
            let mut pcm = [0.; 960];
            assert_eq!(ring.render(&mut pcm).unwrap(), 0, "capture epoch");
            assert_eq!(pcm, [0.; 960]);
            s.step(now).unwrap();
            if state.lock().unwrap().source_acknowledgements == 1 {
                break;
            }
        }
        assert_eq!(state.lock().unwrap().source_acknowledgements, 1);
        state
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.3; 1600]));
        s.step(50).unwrap();
        assert!((0..32).any(|_| {
            let mut pcm = [0.; 960];
            ring.render(&mut pcm).unwrap() > 0 && pcm.iter().any(|v| *v > 0.1)
        }));
        s.stop();
    });
}

#[test]
fn round2_healthy_source_keeps_native_priming_and_cursor_through_mute() {
    crate::host::tests::with_ingress_mute(|signals, host, port, clock, _| {
        let action = rpt_advanced_core::command_language::prepare_runtime_action(
            &serde_json::json!({"action":"rx_mute_toggle","target":"peer","parameter":"2000"}),
        )
        .unwrap();
        let (mut p, mut c) =
            InboundRing::redirected(48000, InboundPolicy::Peer, &signals.reply_target()).unwrap();
        for n in 0..3 {
            assert_eq!(
                p.write_tagged(&[0.4; 4096], 18, n * 4096, &[]).unwrap(),
                4096
            );
        }
        let mut pcm = [0.; 960];
        for _ in 0..4 {
            c.render(&mut pcm).unwrap();
        }
        assert!(pcm.iter().any(|v| *v > 0.1));
        let before = c.observe().unwrap().available_samples;
        assert!(before > 4096);
        host.runtime
            .management_action(port, "mgr", &action, clock)
            .unwrap();
        let timed = c.render_timed_sample().unwrap();
        assert_eq!(timed.sample, 0.);
        assert!(
            timed.provenance.unwrap().position.is_some(),
            "native source coordinate must survive mute"
        );
        assert!(
            c.observe().unwrap().available_samples > 0,
            "primed FIFO kept"
        );
        host.runtime
            .management_action(port, "mgr", &action, clock)
            .unwrap();
        assert_eq!(p.write_tagged(&[0.2; 960], 18, 12288, &[]).unwrap(), 960);
        for _ in 0..16 {
            c.render(&mut pcm).unwrap();
            if pcm.iter().any(|v| *v > 0.1) {
                assert!(pcm.iter().all(|v| *v < 0.35));
                return;
            }
        }
        panic!("post-unmute input never played on the continuing converter");
    });
}

#[test]
fn round2_muted_gap_keeps_the_same_native_plc_and_source_coordinates_as_live_reference() {
    crate::host::tests::with_ingress_mute(|signals, host, port, clock, _| {
        let action = rpt_advanced_core::command_language::prepare_runtime_action(
            &serde_json::json!({"action":"rx_mute_toggle","target":"peer","parameter":"2000"}),
        )
        .unwrap();
        let (mut source, mut reader) =
            InboundRing::redirected(48000, InboundPolicy::Peer, &signals.reply_target()).unwrap();
        let (mut reference_source, mut reference) =
            InboundRing::open(48000, InboundPolicy::Peer).unwrap();
        for producer in [&mut source, &mut reference_source] {
            for n in 0..3 {
                assert_eq!(
                    producer
                        .write_tagged(&[0.4; 4096], 21, n * 4096, &[])
                        .unwrap(),
                    4096
                );
            }
            assert_eq!(producer.gap(800).unwrap(), 800);
        }
        for _ in 0..10 {
            let mut a = [0.; 960];
            let mut b = [0.; 960];
            reader.render(&mut a).unwrap();
            reference.render(&mut b).unwrap();
            assert_eq!(a, b);
        }
        host.runtime
            .management_action(port, "mgr", &action, clock)
            .unwrap();
        let mut plc = 0;
        for _ in 0..4096 {
            let a = reader.render_timed_sample().unwrap();
            let b = reference.render_timed_sample().unwrap();
            let ap = a.provenance.unwrap();
            let bp = b.provenance.unwrap();
            assert_eq!(ap.position, bp.position);
            assert_eq!((ap.gap, ap.plc), (bp.gap, bp.plc));
            assert_eq!(a.sample, 0.);
            assert!(!ap.real);
            if bp.gap && bp.plc {
                plc += 1;
            }
        }
        assert!(
            plc > 0,
            "the native provider synthesized the mapped missing interval"
        );
        let a = reader.observe().unwrap();
        let b = reference.observe().unwrap();
        assert_eq!(a.missing_samples, b.missing_samples);
        assert_eq!(
            a.consecutive_shortfall_samples,
            b.consecutive_shortfall_samples
        );
        host.runtime
            .management_action(port, "mgr", &action, clock)
            .unwrap();
        assert_eq!(
            source.write_tagged(&[0.25; 2048], 21, 13088, &[]).unwrap(),
            2048
        );
        assert!((0..10).any(|_| {
            let mut pcm = [0.; 960];
            reader.render(&mut pcm).unwrap() > 0 && pcm.iter().any(|v| *v > 0.1)
        }));
    });
}

#[test]
fn round3_deferred_echo_burst_keeps_first_key_epoch_through_retry_and_finite_ack() {
    use crate::link::ring::InboundConsumer;
    use rpt_advanced_core::{
        audio::LinkAudioQueue,
        controller::{ControllerSettings, CourtesySettings, NodeController},
        link::{AudioPeer, LinkAudio, Mode, PeerSignals, SourcePosition},
    };
    use std::sync::atomic::AtomicUsize;

    // Observe the actual ring's returned credit without replacing any receive decision.
    struct Observed(InboundConsumer, Arc<AtomicUsize>);
    impl PeerInput for Observed {
        fn source_rate(&self) -> u32 {
            self.0.source_rate()
        }
        fn signals(&self) -> &PeerSignals {
            self.0.signals()
        }
        fn available(&self) -> u64 {
            self.0.available()
        }
        fn finite_playout(&self) -> Option<bool> {
            self.0.finite_playout()
        }
        fn receive_audio_current(&self) -> bool {
            self.0.receive_audio_current()
        }
        fn native_real_count(&self, audible: usize) -> usize {
            self.0.native_real_count(audible)
        }
        fn render(&mut self, samples: &mut [f32]) -> Option<usize> {
            let accepted = self.0.render(samples).ok()?;
            self.1.fetch_add(accepted, Ordering::Relaxed);
            Some(accepted)
        }
    }

    crate::host::tests::with_ingress_mute(|signals, host, port, clock, _| {
        let (mut session, _control, consumer, state) = round2_echo(signals);
        let credit = Arc::new(AtomicUsize::new(0));
        let (outbound, _) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
        let peer = AudioPeer::new(
            "2000",
            Mode::TRANSCEIVE,
            Observed(consumer, credit.clone()),
            outbound,
            960,
            0,
        )
        .unwrap();
        let (mut links, _dispatch) = LinkAudio::new(vec![peer], 960).unwrap();
        let (mut controller, _owner) = NodeController::new(
            ControllerSettings {
                hang_ms: 0,
                ..ControllerSettings::default()
            },
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();
        let mut render = || {
            let mut pcm = [0.; 960];
            let keyed = links
                .process(&mut controller, false, &mut pcm, SourcePosition::default())
                .unwrap();
            (keyed, pcm, credit.swap(0, Ordering::Relaxed))
        };
        let mute = rpt_advanced_core::command_language::prepare_runtime_action(
            &serde_json::json!({"action":"rx_mute_toggle","target":"peer","parameter":"2000"}),
        )
        .unwrap();
        state
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.25; 1600]));
        session.step(1).unwrap();
        assert!(session.source_finish.is_some());
        let (key, pcm, real) = render();
        assert!(key && real > 0 && pcm.iter().any(|v| *v > 0.1));
        host.runtime
            .management_action(port, "manager", &mute, clock)
            .unwrap();
        {
            let mut state = state.lock().unwrap();
            state.source_interleave = true;
            state.input.push_back(Input::Audio(vec![0.75; 1600]));
        }
        session.step(2).unwrap();
        assert_eq!(
            state.lock().unwrap().source_credits.last(),
            Some(&(1600, 0))
        );
        assert_eq!(state.lock().unwrap().source_acknowledgements, 0);
        host.runtime
            .management_action(port, "manager", &mute, clock)
            .unwrap();

        let mut raw_second = false;
        for now in 3..80 {
            let ack = state.lock().unwrap().source_acknowledgements;
            if ack == 2 {
                break;
            }
            if ack == 1 && session.inbound.signals().radio_keyed() {
                raw_second = true;
            }
            let (key, pcm, real) = render();
            assert_eq!(real, 0);
            assert_eq!(pcm, [0.; 960]);
            assert!(
                !key,
                "deferred finite audio keyed the transmitter, acknowledgements={ack}"
            );
            session.step(now).unwrap();
        }
        assert!(
            raw_second,
            "the provider selected the held burst on a later read"
        );
        assert_eq!(state.lock().unwrap().source_completions, [1, 1]);

        state
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.4; 1600]));
        session.step(80).unwrap();
        let mut heard = false;
        for now in 81..120 {
            let (key, pcm, real) = render();
            heard |= key && real > 0 && pcm.iter().any(|v| *v > 0.1);
            session.step(now).unwrap();
            if state.lock().unwrap().source_acknowledgements == 3 {
                break;
            }
        }
        assert!(heard, "fresh third burst must produce PCM and PTT");
        assert_eq!(state.lock().unwrap().source_completions, [1, 1, 1]);
        assert!(!session.inbound.signals().radio_keyed());
        session.stop();
    });
}

#[cfg(target_os = "linux")]
#[test]
fn retiring_an_outgoing_call_during_media_delivery_before_station_attachment_stops_the_owner() {
    use crate::link::private_phone;
    use rpt_advanced_core::link::{PeerSignals, PhoneSource};

    let (io, provider) = private_phone_peer_on("1000");
    let (account_generation, call_generation) = io.generations();
    let source = PhoneSource::new(
        io.phone_account().unwrap().clone(),
        account_generation,
        io.identity().call_id().unwrap(),
        call_generation,
        1,
    )
    .unwrap();
    let activity = PeerSignals::for_outgoing_phone(source);
    let reply = activity.reply_target();
    let (mut session, control) =
        private_phone::Session::new(io, reply.clone(), std::time::Instant::now(), 2).unwrap();
    let turn = |owner: &mut private_phone::Session| {
        // SAFETY: The synchronous callback has exclusive access to this live owner.
        unsafe { private_phone::step(std::ptr::from_mut(owner).cast()) }
    };

    assert!(reply.phone_media_allowed());
    provider
        .lock()
        .unwrap()
        .input
        .extend([Input::Audio(vec![0.25; 160]), Input::Gap(80)]);
    assert_eq!(turn(&mut session), 0);
    assert_eq!(turn(&mut session), 0);
    assert_eq!(
        provider.lock().unwrap().source_credits,
        [(0, 160), (160, 80)]
    );
    let readings = control.status_meters(call_generation);
    assert!(readings.decoded.measurement.is_none());
    assert!(readings.native_ingress.is_none());

    {
        let mut state = provider.lock().unwrap();
        state.retire_before_audio = Some(reply.clone());
        state
            .input
            .extend([Input::Audio(vec![0.25; 160]), Input::Gap(80)]);
    }
    assert_eq!(turn(&mut session), -1);
    assert!(session.stop.load(std::sync::atomic::Ordering::Acquire));
    assert!(!reply.phone_media_allowed());
    assert_eq!(turn(&mut session), -1);
    let state = provider.lock().unwrap();
    assert!(!state.source_closed);
    assert_eq!(state.source_credits, [(0, 160), (160, 80), (240, 160)]);
    assert!(matches!(state.input.front(), Some(Input::Gap(80))));
    assert!(
        control
            .status_meters(call_generation)
            .decoded
            .measurement
            .is_none()
    );
}

#[test]
fn asl_watch_binds_the_original_packet_to_both_serials_and_its_receive_window() {
    let packet = AslObservation {
        struct_size: size_of::<AslObservation>() as u32,
        abi_version: 1,
        now_ns: 40,
        release_serial: 3,
        key_serial: 3,
        voice_serial: 3,
        tagged_through: 160,
        pcm_position: 0,
        pcm_frames: 160,
        pcm_born_ns: 30,
        pcm_expires: 200_000_030,
    };
    let mut watch = AslWatch::default();
    assert!(watch.admit(packet, 160).is_none());
    assert!(watch.observe(AslObservation {
        now_ns: 20,
        ..packet
    }));
    assert_eq!(watch.cutoff, 20);
    for count in [0, 159] {
        assert!(watch.admit(packet, count).is_none());
    }
    for invalid in [
        AslObservation {
            pcm_born_ns: 41,
            ..packet
        },
        AslObservation {
            key_serial: 2,
            ..packet
        },
        AslObservation {
            voice_serial: 2,
            ..packet
        },
        AslObservation {
            now_ns: packet.pcm_expires,
            ..packet
        },
    ] {
        assert!(watch.admit(invalid, 160).is_none());
        assert_eq!(watch.end, 0);
    }
    let pcm = watch.admit(packet, 160).unwrap();
    assert!(watch.admit(packet, 160).is_none());
    assert!(!pcm.current(AslObservation {
        release_serial: 4,
        ..packet
    }));
    for (key_serial, voice_serial) in [(3, 2), (2, 3)] {
        let mut live = AslWatch::default();
        live.observe(AslObservation {
            now_ns: 20,
            ..packet
        });
        assert!(live.accepted(pcm).is_some());
        assert!(live.observe(AslObservation {
            key_serial,
            voice_serial,
            ..packet
        }));
        assert_eq!(live.deadline, 0);
    }
}

fn keyed_asl_without_audio() -> (
    PeerSession,
    PeerControl,
    Shared,
    crate::link::ring::InboundConsumer,
) {
    let (io, state) = observed_asl_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    let (inbound, renderer) =
        InboundRing::redirected(48000, InboundPolicy::Peer, &control.reply_target()).unwrap();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: false,
            outbound,
        })
        .ok()
        .unwrap();
    report_asl(&state, 20, 1, true, 160, None);
    state
        .lock()
        .unwrap()
        .input
        .push_back(Input::Text(b"!NEWKEY!"));
    session.step(0).unwrap();
    (session, control, state, renderer)
}

fn active_asl() -> (
    PeerSession,
    PeerControl,
    Shared,
    crate::link::ring::InboundConsumer,
) {
    let (mut session, control, state, renderer) = keyed_asl_without_audio();
    report_asl(&state, 40, 1, true, 160, Some((0, 30)));
    session.step(1).unwrap();
    assert_eq!(session.asl_radio.deadline, ASL_SILENCE_NS + 30);
    (session, control, state, renderer)
}

#[test]
fn asl_key_without_audio_disconnects_without_a_finite_tail() {
    let (mut session, control, state, renderer) = keyed_asl_without_audio();
    assert!(session.sync_asl_radio().unwrap().is_some());
    assert!(session.asl_radio.enabled);
    assert_eq!(session.asl_radio.deadline, 0);
    assert_eq!(renderer.finite_playout(), None);
    state.lock().unwrap().remote_hangup = true;
    assert_eq!(session.step(1), Err(Error::RemoteHangup));
    assert!(control.ended());
    assert_eq!(renderer.finite_playout(), None);
}

#[test]
fn asl_disconnect_from_snapshot_or_read_seals_only_the_accepted_prefix() {
    // Disconnect at the first poll, at the pre-read refresh, or in the read.
    for polls in 0..=2 {
        let (mut session, control, state, mut renderer) = active_asl();
        {
            let mut peer = state.lock().unwrap();
            let live = peer.asl_observation.unwrap();
            peer.asl_queued.extend(std::iter::repeat_n(live, polls));
            peer.remote_hangup = true;
            peer.input.push_back(Input::Audio(vec![-0.5; 160]));
        }
        session.step(2).unwrap();
        assert!(session.source_terminal);
        assert!(!control.ended());
        assert_eq!(renderer.finite_playout(), Some(true));
        let mut audible = false;
        for _ in 0..8 {
            let mut output = [0.0; 960];
            renderer.render(&mut output).unwrap();
            audible |= output.iter().any(|s| *s > 0.04);
            if renderer.finite_playout() == Some(false) {
                break;
            }
        }
        assert!(audible);
        assert_eq!(renderer.finite_playout(), Some(false));
        assert_eq!(session.step(3), Err(Error::RemoteHangup));
        assert!(control.ended());
        assert_eq!(state.lock().unwrap().input.len(), 1);
    }
}

#[test]
fn asl_rechecks_release_after_text_or_pcm_and_fences_regressed_observations() {
    for input in [Input::Text(b"!NEWKEY!"), Input::Audio(vec![0.5; 160])] {
        let (mut session, _control, state, renderer) = active_asl();
        let before = session.inbound.signals().pcm_epoch();
        {
            let mut peer = state.lock().unwrap();
            let live = peer.asl_observation.unwrap();
            peer.asl_queued.extend([live, live]);
            peer.input.push_back(input);
        }
        report_asl(&state, 60, 2, false, 160, None);
        session.step(2).unwrap();
        assert_eq!(renderer.finite_playout(), Some(true));
        assert_eq!(session.inbound.signals().pcm_epoch(), before);
    }

    let (mut session, control, state, _renderer) = active_asl();
    let before = session.inbound.signals().pcm_epoch();
    state
        .lock()
        .unwrap()
        .input
        .extend([Input::Gap(160), Input::RadioUnkey, Input::RadioKey]);
    for turn in 2..=4 {
        session.step(turn).unwrap();
        assert_eq!(session.inbound.signals().pcm_epoch(), before);
        assert_eq!(session.asl_radio.deadline, ASL_SILENCE_NS + 30);
    }
    report_asl(&state, 100, 0, true, 160, None);
    assert_eq!(session.step(5), Err(Error::InvalidFrame));
    assert!(session.inbound.signals().ended());
    assert!(control.ended());
}

#[test]
fn asl_redirect_or_local_fence_cannot_transfer_an_old_receive_grant() {
    let (mut session, mut control, state, _renderer) = active_asl();
    let (inbound, _next) =
        InboundRing::redirected(48000, InboundPolicy::Peer, &control.reply_target()).unwrap();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 1,
            dtmf_muting: false,
            outbound,
        })
        .ok()
        .unwrap();
    session.step(2).unwrap();
    assert_eq!(session.asl_radio.deadline, 0);
    assert_ne!(session.inbound.signals().receive_epoch() & 1, 0);
    report_asl(&state, 60, 1, true, 320, Some((160, 55)));
    session.step(3).unwrap();
    assert_eq!(session.asl_radio.deadline, ASL_SILENCE_NS + 55);
    session.inbound.signals().set_asl_receive_fenced(true);
    report_asl(&state, 70, 2, false, 320, None);
    session.step(4).unwrap();
    assert!(session.asl_tail_epoch.is_none());
    assert_eq!(session.asl_radio.deadline, 0);
}

#[test]
fn terminal_echo_retries_mute_credit_and_propagates_a_failed_finish_without_ack() {
    for failed in [false, true] {
        let (io, state) = source_peer();
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        let (mut session, mut control) =
            PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
        let (inbound, mut renderer) = if failed {
            crate::link::ring::tests::failed_finish_status_endpoints()
        } else {
            crate::link::ring::tests::delayed_mute_endpoints(false)
        };
        let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
            .unwrap()
            .into_endpoints();
        control
            .send(Command::Redirect {
                inbound,
                ingress_graph_generation: 0,
                dtmf_muting: true,
                outbound,
            })
            .ok()
            .unwrap();
        {
            let mut peer = state.lock().unwrap();
            peer.close_after_credit = true;
            if failed {
                peer.input.push_back(Input::Audio(vec![0.25; 640]));
            } else {
                peer.input
                    .extend([Input::Audio(five_tone(256)), Input::Gap(160)]);
            }
        }
        if failed {
            assert_eq!(session.step(0), Err(Error::Write));
        } else {
            session.step(0).unwrap();
            assert!(session.source_terminal && session.source_dirty);
            assert!(session.source_finish.is_none());
            assert!(renderer.signals().dtmf_muted());
            session.step(10).unwrap();
            assert!(session.source_finish.is_some());
            assert!(!renderer.signals().dtmf_muted());
            for _ in 0..16 {
                renderer.render(&mut [0.0; 960]).unwrap();
                if renderer.finite_playout() == Some(false) {
                    break;
                }
            }
            assert_eq!(renderer.finite_playout(), Some(false));
            assert_eq!(session.step(20), Err(Error::Hangup));
        }
        assert!(control.ended());
        assert_eq!(state.lock().unwrap().source_acknowledgements, 0);
    }
}

#[test]
fn asl_pending_suffix_needs_the_same_epoch_serial_and_unexpired_proof() {
    let (mut session, _control, state, renderer) = active_asl();
    let epoch = session.inbound.signals().receive_epoch();
    let before = session.inbound.signals().pcm_epoch();
    let mut snapshot = state.lock().unwrap().asl_observation.unwrap();
    let pending = |serial, epoch| PendingInput::Audio {
        fallback_deadline: None,
        next: 80,
        len: 160,
        epoch,
        asl: Some(AslPcm {
            serial,
            born: 30,
            expires: 200,
        }),
    };
    session.pending_input = Some(pending(1, epoch));
    snapshot.now_ns = 200;
    session.flush_pending_input(2, Some(snapshot)).unwrap();
    assert!(session.pending_input.is_none());
    for (serial, queued) in [(0, epoch), (1, epoch - 2)] {
        session.pending_input = Some(pending(serial, queued));
        session.begin_asl_tail(Some(1), 200, false);
        assert!(session.pending_input.is_none());
    }
    session.pending_input = Some(pending(1, epoch));
    session.begin_asl_tail(Some(1), 200, false);
    assert!(session.pending_input.is_some());
    session.inbound.signals().set_asl_receive_fenced(true);
    session.poll_asl_tail(3).unwrap();
    assert!(session.pending_input.is_none());
    assert_eq!(session.inbound.signals().pcm_epoch(), before);
    assert_eq!(renderer.finite_playout(), Some(true));
}

#[test]
fn asl_tail_started_after_a_local_fence_cannot_reopen_receive() {
    let (mut session, _control, _state, renderer) = active_asl();
    session.inbound.signals().set_asl_receive_fenced(true);
    let epoch = session.inbound.signals().receive_epoch();
    assert_ne!(epoch & 1, 0);
    let before = session.inbound.signals().pcm_epoch();
    session.begin_asl_tail(Some(1), u64::MAX, true);
    assert_eq!(session.asl_tail_epoch, Some(epoch));
    session.poll_asl_tail(2).unwrap();
    assert!(session.pending_input.is_none());
    assert_eq!(session.inbound.signals().pcm_epoch(), before);
    assert_ne!(session.inbound.signals().receive_epoch() & 1, 0);
    assert_eq!(renderer.finite_playout(), Some(true));
}

#[test]
fn asl_terminal_waits_for_ring_space_and_never_treats_a_failed_token_as_drained() {
    let (mut session, _control, _state, mut renderer) = active_asl();
    let epoch = session.inbound.signals().receive_epoch();
    let room = renderer.observe().unwrap().capacity_samples;
    let mut filled = renderer.observe().unwrap().available_samples;
    while filled < room {
        let count = (room - filled).min(960) as usize;
        assert_eq!(session.inbound.write(&[0.125; 960][..count]), Ok(count));
        filled += count as u64;
    }
    session.pending_pcm[..160].fill(-0.25);
    session.pending_input = Some(PendingInput::Audio {
        fallback_deadline: None,
        next: 0,
        len: 160,
        epoch,
        asl: Some(AslPcm {
            serial: 1,
            born: 30,
            expires: 200_000_030,
        }),
    });
    session.begin_asl_tail(Some(1), u64::MAX, true);
    session.poll_asl_tail(2).unwrap();
    assert!(session.pending_input.is_some());
    assert_eq!(renderer.finite_playout(), None);
    for _ in 0..8 {
        renderer.render(&mut [0.0; 960]).unwrap();
        session.poll_asl_tail(3).unwrap();
        if session.pending_input.is_none() {
            break;
        }
    }
    assert!(session.pending_input.is_none());
    assert_eq!(renderer.finite_playout(), Some(true));

    let (mut session, _control, _, _) = make_session("1000");
    let (writer, _reader) = crate::link::ring::tests::failed_peer_finish_endpoints(false);
    session.inbound = writer;
    assert_eq!(session.inbound.write(&[0.25; 160]), Ok(160));
    session.begin_asl_tail(Some(1), u64::MAX, true);
    assert_eq!(session.poll_asl_tail(0), Err(Error::Write));
}

#[test]
fn asl_local_stop_during_accepted_audio_does_not_become_a_remote_tail() {
    let (mut session, control, state, renderer) = active_asl();
    assert!(session.asl_radio.enabled);
    assert_ne!(session.asl_radio.deadline, 0);
    assert_eq!(renderer.finite_playout(), None);
    session.stop();
    state.lock().unwrap().remote_hangup = true;
    assert_eq!(session.step(2), Err(Error::Hangup));
    assert!(control.ended());
    assert!(!control.remote_hung_up());
    assert!(session.asl_tail_epoch.is_none());
    assert!(session.source_finish.is_none());
}

#[test]
fn asl_unkey_then_disconnect_waits_for_the_existing_playout_boundary() {
    let (mut session, control, state, mut renderer) = active_asl();
    report_asl(&state, 60, 2, false, 160, None);
    session.step(2).unwrap();
    assert_eq!(renderer.finite_playout(), Some(true));
    assert!(!session.source_terminal);
    state.lock().unwrap().remote_hangup = true;
    let start = Instant::now();
    session.step(2).unwrap();
    assert!(!control.ended());
    let mut audible = false;
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(20));
        let mut output = [0.0; 960];
        renderer.render(&mut output).unwrap();
        audible |= output.iter().any(|s| *s > 0.04);
        let now_ms = 2 + start.elapsed().as_millis() as u64;
        if renderer.finite_playout() == Some(false) {
            session.step(now_ms).unwrap();
            assert!(session.asl_tail_epoch.is_none());
            assert!(!control.ended());
            assert_eq!(session.step(now_ms), Err(Error::RemoteHangup));
            break;
        }
        session.step(now_ms).unwrap();
        assert!(!control.ended());
    }
    assert!(audible);
    assert!(control.ended());
    assert!(control.remote_hung_up());
}

#[test]
fn asl_transport_failure_drains_accepted_audio_but_not_an_empty_key() {
    let (mut session, control, state, renderer) = keyed_asl_without_audio();
    assert!(session.asl_radio.enabled);
    assert_eq!(session.asl_radio.deadline, 0);
    state.lock().unwrap().fail_ready = true;
    assert_eq!(session.step(2), Err(Error::Hangup));
    assert!(control.ended());
    assert_eq!(renderer.finite_playout(), None);

    let (mut session, control, state, mut renderer) = active_asl();
    state.lock().unwrap().fail_ready = true;
    let start = Instant::now();
    session.step(2).unwrap();
    assert!(!control.ended());
    assert!(session.source_terminal);
    assert_eq!(renderer.finite_playout(), Some(true));
    let mut audible = false;
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(20));
        let mut output = [0.0; 960];
        renderer.render(&mut output).unwrap();
        audible |= output.iter().any(|sample| *sample > 0.04);
        let now_ms = 2 + start.elapsed().as_millis() as u64;
        if renderer.finite_playout() == Some(false) {
            assert_eq!(session.step(now_ms), Err(Error::RemoteHangup));
            break;
        }
        session.step(now_ms).unwrap();
        assert!(!control.ended());
    }
    assert!(audible);
    assert!(control.ended());
    assert_eq!(renderer.finite_playout(), Some(false));
}

#[test]
fn asl_disconnect_before_first_snapshot_does_not_start_a_tail() {
    let (io, state) = observed_asl_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, control) = PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    assert!(!session.asl_radio.enabled);
    state.lock().unwrap().remote_hangup = true;
    assert_eq!(session.step(0), Err(Error::RemoteHangup));
    assert!(control.ended());
    assert!(session.asl_tail_epoch.is_none());
    assert!(session.source_finish.is_none());
}

#[test]
fn asl_graph_retired_before_transport_failure_cannot_open_a_new_tail() {
    let (mut session, control, state, renderer) = active_asl();
    assert!(session.asl_radio.enabled);
    assert_ne!(session.asl_radio.deadline, 0);
    assert_eq!(renderer.finite_playout(), None);
    assert!(!session.stop.load(Ordering::Acquire));
    // The graph may retire the selected receive owner independently of the
    // protocol stop request. An I/O failure must not revive the retired graph's audio.
    let accepted = session.inbound.signals().pcm_epoch();
    session.inbound.signals().end();
    assert!(session.inbound.signals().ended());
    state.lock().unwrap().fail_ready = true;
    assert_eq!(session.step(2), Err(Error::Hangup));
    assert!(control.ended());
    assert!(session.asl_tail_epoch.is_none());
    assert!(session.source_finish.is_none());
    assert_eq!(renderer.finite_playout(), None);
    assert_eq!(session.inbound.signals().pcm_epoch(), accepted);
}

#[test]
fn asl_control_retirement_wins_over_pending_transport_failure() {
    let (mut session, control, state, renderer) = active_asl();
    assert!(session.asl_radio.enabled);
    assert_ne!(session.asl_radio.deadline, 0);
    assert_eq!(renderer.finite_playout(), None);
    let accepted = session.inbound.signals().pcm_epoch();
    state.lock().unwrap().fail_ready = true;
    // The separate Product control owner stops the peer out of band before
    // the next serialized transport iteration, with accepted PCM pending.
    control.stop();
    assert!(session.stop.load(Ordering::Acquire));
    assert_eq!(session.step(2), Err(Error::Hangup));
    assert!(control.ended());
    assert!(!control.remote_hung_up());
    assert!(session.asl_tail_epoch.is_none());
    assert!(session.source_finish.is_none());
    assert_eq!(renderer.finite_playout(), None);
    assert_eq!(session.inbound.signals().pcm_epoch(), accepted);
}

#[test]
fn asl_graph_retirement_wins_over_remote_eof_from_the_actual_read_turn() {
    let (mut session, control, state, renderer) = active_asl();
    let accepted = session.inbound.signals().pcm_epoch();
    session.inbound.signals().end();
    {
        let mut peer = state.lock().unwrap();
        let live = peer.asl_observation.unwrap();
        peer.asl_queued.extend([live, live]);
        peer.ready_without_input = true;
        peer.remote_hangup = true;
    }
    // The two real snapshots are still current; EOF is first reported by
    // the following provider read, after the actual graph has retired.
    assert_eq!(session.step(2), Err(Error::RemoteHangup));
    assert!(control.ended());
    assert!(session.asl_tail_epoch.is_none());
    assert!(session.source_finish.is_none());
    assert_eq!(renderer.finite_playout(), None);
    assert_eq!(session.inbound.signals().pcm_epoch(), accepted);
}

#[test]
fn asl_control_stop_during_ready_turn_wins_over_late_remote_eof() {
    let (mut session, control, state, renderer) = active_asl();
    let accepted = session.inbound.signals().pcm_epoch();
    let pause = Arc::new(std::sync::Barrier::new(2));
    {
        let mut peer = state.lock().unwrap();
        let live = peer.asl_observation.unwrap();
        peer.asl_queued.extend([live, live]);
        peer.ready_without_input = true;
        peer.remote_hangup = true;
        peer.pause = Some(pause.clone());
    }
    let owner = thread::spawn(move || {
        let result = session.step(2);
        (session, result)
    });
    pause.wait();
    control.stop();
    pause.wait();
    let (session, result) = owner.join().unwrap();
    assert_eq!(result, Err(Error::RemoteHangup));
    assert!(control.ended());
    assert!(!control.remote_hung_up());
    assert!(session.asl_tail_epoch.is_none());
    assert!(session.source_finish.is_none());
    assert_eq!(renderer.finite_playout(), None);
    assert_eq!(session.inbound.signals().pcm_epoch(), accepted);
}

#[test]
fn native_gap83_closed_empty_echo_turn_preserves_its_started_finish() {
    let (io, state) = source_peer();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    let (mut session, mut control) =
        PeerSession::prepare(io, outbound, "1000", "2000", true).unwrap();
    let (inbound, mut renderer) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
    let (_, outbound) = rpt_advanced_core::audio::LinkAudioQueue::new(9600, 64)
        .unwrap()
        .into_endpoints();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: true,
            outbound,
        })
        .ok()
        .unwrap();
    // The external protocol owner reports an empty finite turn, not PCM.
    state.lock().unwrap().source_finish = true;
    session.step(0).unwrap();
    assert!(!session.source_dirty);
    assert!(session.source_finish.is_some());
    state.lock().unwrap().source_closed = true;
    let result = session.step(1);
    if result.is_ok() {
        assert!(session.source_terminal);
        for now in 2..20 {
            renderer.render(&mut [0.0; 480]).unwrap();
            if session.step(now).is_err() {
                break;
            }
        }
    } else {
        assert_eq!(result, Err(Error::Hangup));
    }
    assert!(control.ended());
    assert_eq!(state.lock().unwrap().source_acknowledgements, 0);
    eprintln!("ACTUAL_EMPTY_FINITE_ECHO_TURN_RETIRED_WITHOUT_ACK");
}

#[test]
fn leading_gaps_cannot_prevent_the_first_real_pcm_after_redirect() {
    let (mut session, mut control, state, _) = make_session("1000");
    let (inbound, mut consumer) = InboundRing::open(48000, InboundPolicy::Peer).unwrap();
    control
        .send(Command::Redirect {
            inbound,
            ingress_graph_generation: 0,
            dtmf_muting: true,
            outbound: rpt_advanced_core::audio::LinkAudioQueue::new(960, 64)
                .unwrap()
                .into_endpoints()
                .1,
        })
        .ok()
        .unwrap();
    session.step(0).unwrap();
    let mut queue = state.lock().unwrap();
    queue.input.push_back(Input::Gap(160));
    queue.input.push_back(Input::Gap(16_416));
    queue.input.push_back(Input::Audio(vec![0.25; 160]));
    drop(queue);
    let mut scratch = [1.0; 960];
    session.step(1).unwrap();
    consumer.silence(&mut scratch);
    assert_eq!(consumer.available(), 160);
    for now in 2..=8 {
        session.step(now).unwrap();
    }
    assert_eq!(consumer.available(), 16_576);
    assert_eq!(session.inbound.signals().pcm_epoch(), 0);
    assert!(!session.inbound.signals().radio_keyed());
    consumer.silence(&mut scratch);
    assert!(scratch.iter().all(|sample| *sample == 0.0));
    assert!(consumer.available() < 16_576);
    for now in 9..=11 {
        session.step(now).unwrap();
    }
    assert!(state.lock().unwrap().input.is_empty());
    assert!(session.pending_input.is_none());
    assert_eq!(session.inbound.signals().pcm_epoch(), 1);
    assert!(!session.inbound.signals().radio_keyed());
    let remaining = consumer.available();
    consumer.silence(&mut scratch);
    assert_eq!(consumer.available(), remaining);
}

#[test]
fn asl_mixer_receives_only_the_remaining_packet_lifetime() {
    let mut watch = AslWatch::default();
    let gateway_now = 86_400_000_000_000;
    assert_eq!(
        watch.station_deadline(gateway_now, gateway_now + 800_000_000),
        0
    );
    watch.station_at_observation = Some(5_000_000_000);
    assert_eq!(
        watch.station_deadline(gateway_now, gateway_now + 800_000_000),
        5_800_000_000
    );
    assert_eq!(watch.station_deadline(gateway_now, gateway_now - 1), 0);
}

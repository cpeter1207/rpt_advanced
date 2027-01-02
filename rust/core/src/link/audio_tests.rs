use super::*;
use crate::audio::{LinkAudioConsumer, LinkAudioQueue};
use crate::controller::{ControllerSettings, CourtesySettings};

#[path = "text_audio_tests.rs"]
mod text;

#[test]
fn idle_peer_processing_follows_the_native_clock_without_consuming_media() {
    struct ClockedInput {
        signals: PeerSignals,
        available: u64,
        real: Option<usize>,
        finite: Option<bool>,
        renders: usize,
        rendered_samples: usize,
        silent_samples: usize,
    }
    impl PeerInput for ClockedInput {
        fn source_rate(&self) -> u32 {
            48_000
        }
        fn signals(&self) -> &PeerSignals {
            &self.signals
        }
        fn available(&self) -> u64 {
            self.available
        }
        fn finite_playout(&self) -> Option<bool> {
            self.finite
        }
        fn render(&mut self, output: &mut [f32]) -> Option<usize> {
            self.renders += 1;
            self.rendered_samples += output.len();
            output.fill(0.25);
            self.real
        }
        fn silence(&mut self, scratch: &mut [f32]) {
            self.silent_samples += scratch.len();
            // A stateful graph tail must never become media or activity.
            scratch.fill(9.0);
        }
    }
    fn tick(links: &mut LinkAudio<ClockedInput>, controller: &mut NodeController, count: usize) {
        links
            .process(
                controller,
                false,
                &mut [0.0; 960][..count],
                SourcePosition::default(),
            )
            .unwrap();
    }
    let mut input = ClockedInput {
        signals: PeerSignals::new(),
        available: 0,
        real: Some(0),
        finite: None,
        renders: 0,
        rendered_samples: 0,
        silent_samples: 0,
    };
    assert!(!input.source_timing_available());
    assert_eq!(input.render_timed_sample(), None);
    assert_eq!(
        input.renders, 0,
        "absent timed capability cannot consume legacy input"
    );
    let (writer, _reader) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let peer = AudioPeer::new("200", Mode::TRANSCEIVE, input, writer, 960, 0).unwrap();
    let (mut links, _dispatcher) = LinkAudio::new(vec![peer], 960).unwrap();
    let (mut controller, _control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    for count in [3, 17] {
        tick(&mut links, &mut controller, count);
    }
    assert_eq!(links.peers[0].input.silent_samples, 20);
    assert_eq!(links.peers[0].input.renders, 0);
    assert_eq!(links.peers[0].input.available, 0);
    assert!(!links.peers[0].active);
    assert_eq!(links.peers[0].input.signals.activity_edge(), 0);
    assert!(
        links.peers[0].audio[..17]
            .iter()
            .all(|sample| *sample == 0.0)
    );

    links.peers[0].input.available = 12_480;
    links.peers[0].input.real = Some(480);
    links.peers[0].input.signals.publish_pcm();
    links.peers[0].input.signals.set_radio_keyed(true);
    tick(&mut links, &mut controller, 480);
    assert!(links.peers[0].active);
    links.peers[0].input.available = 0;
    links.peers[0].input.real = Some(0);
    links.peers[0].input.signals.set_radio_keyed(false);
    for _ in 0..3 {
        tick(&mut links, &mut controller, 960);
    }
    assert_eq!(links.peers[0].input.renders, 4);
    assert_eq!(links.peers[0].input.rendered_samples, 480 + 2_880);
    assert_eq!(links.peers[0].input.silent_samples, 20);
    assert!(!links.peers[0].active);
    let unkey_edge = links.peers[0].input.signals.activity_edge();
    tick(&mut links, &mut controller, 479);
    assert_eq!(links.peers[0].input.renders, 4);
    assert_eq!(links.peers[0].input.silent_samples, 499);
    assert_eq!(links.peers[0].input.signals.activity_edge(), unkey_edge);

    links.peers[0].input.finite = Some(true);
    tick(&mut links, &mut controller, 17);
    assert_eq!(links.peers[0].input.renders, 5);
    assert_eq!(links.peers[0].input.silent_samples, 499);
    links.peers[0].input.finite = Some(false);
    tick(&mut links, &mut controller, 1);
    links.peers[0].input.finite = Some(true);
    links.peers[0].input.signals.end();
    tick(&mut links, &mut controller, 3);
    assert_eq!(links.peers[0].input.renders, 5);
    assert_eq!(links.peers[0].input.silent_samples, 503);
    assert!(!links.peers[0].active);
}

struct FiniteInput {
    signals: PeerSignals,
    samples: std::collections::VecDeque<f32>,
}
impl PeerInput for FiniteInput {
    fn source_rate(&self) -> u32 {
        48000
    }
    fn signals(&self) -> &PeerSignals {
        &self.signals
    }
    fn available(&self) -> u64 {
        self.samples.len() as u64
    }
    fn render(&mut self, output: &mut [f32]) -> Option<usize> {
        let count = output.len().min(self.samples.len());
        for sample in &mut output[..count] {
            *sample = self.samples.pop_front().unwrap();
        }
        output[count..].fill(0.0);
        Some(count)
    }
}

#[test]
fn retained_private_policy_holds_network_isolation_until_confirmed() {
    use crate::link::{PhoneAccountId, PhoneCallId, PhoneSource};
    let private = PhoneSource::new(
        PhoneAccountId::new("account").unwrap(),
        1,
        PhoneCallId::new([3; 16]).unwrap(),
        1,
        3,
    )
    .unwrap();
    let handset = PeerSignals::for_phone(private.clone());
    assert!(handset.authenticate_phone());
    let grant = handset.reply_target();
    let permit = Arc::new(AtomicBool::new(false));
    let queue = || LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let (source_writer, _source_out) = queue();
    let (dest_writer, mut dest_out) = queue();
    let (handset_writer, mut handset_out) = queue();
    let (listener_writer, mut listener_out) = queue();
    let source = FiniteInput {
        signals: PeerSignals::new(),
        samples: vec![0.25; 48_000 * 260 / 1_000].into(),
    };
    source.signals.publish_pcm();
    source.signals.set_radio_keyed(true);
    let direct = AudioPeer::new("100", Mode::TRANSCEIVE, source, source_writer, 4, 0).unwrap();
    let dest = AudioPeer::new(
        "200",
        Mode::TRANSCEIVE,
        FiniteInput {
            signals: PeerSignals::new(),
            samples: Default::default(),
        },
        dest_writer,
        4,
        0,
    )
    .unwrap();
    let redirected = PeerSignals::redirected(&grant);
    redirected.set_radio_keyed(true);
    let caller = AudioPeer::for_phone(
        &private,
        &grant,
        Mode::phone(false),
        FiniteInput {
            signals: redirected,
            samples: Default::default(),
        },
        handset_writer,
        4,
    )
    .unwrap()
    .with_phone_policy(false, true, Arc::clone(&permit));
    let listener = FiniteInput {
        signals: PeerSignals::new(),
        samples: vec![0.5; 48_000 * 260 / 1_000].into(),
    };
    listener.signals.publish_pcm();
    listener.signals.set_radio_keyed(true);
    let listener = AudioPeer::new("300", Mode::LISTEN, listener, listener_writer, 4, 0)
        .unwrap()
        .with_phone_policy(true, true, Arc::clone(&permit));
    let (mut graph, mut dispatch) =
        LinkAudio::new(vec![direct, dest, caller, listener], 4).unwrap();
    let (mut node, _control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    for confirmed in [false, true] {
        permit.store(confirmed, Ordering::Release);
        let mut rf = [0.0; 4];
        graph
            .process(&mut node, false, &mut rf, SourcePosition::default())
            .unwrap();
        dispatch.dispatch(1);
        let mut samples = [0.0; 4];
        assert_eq!(dest_out.read_span(&mut samples).is_some(), confirmed);
        assert_eq!(samples, if confirmed { [0.25; 4] } else { [0.0; 4] });
        let mut handset_pcm = [0.0; 4];
        assert_eq!(handset_out.read_span(&mut handset_pcm).is_some(), confirmed);
        assert_eq!(handset_pcm, samples);
        let mut listener_pcm = [0.0; 4];
        assert_eq!(
            listener_out.read_span(&mut listener_pcm).is_some(),
            confirmed
        );
        assert_eq!(listener_pcm, samples);
    }

    assert!(
        graph.peers[2].active,
        "the confirmed caller has a valid key"
    );
    assert!(
        graph.peers[3].active,
        "the listen-only link supplied a native key"
    );
    graph.peers[2].input.signals().end();
    graph
        .process(&mut node, false, &mut [0.0; 4], SourcePosition::default())
        .unwrap();
    dispatch.dispatch(1);
    assert!(
        grant.phone_media_allowed(),
        "the call retains separate control"
    );
    assert!(!graph.peers[2].active);
    assert!(handset_out.read_span(&mut [0.0; 4]).is_none());
    let mut samples = [0.0; 4];
    assert!(dest_out.read_span(&mut samples).is_some());
    assert_eq!(samples, [0.25; 4]);
}

#[test]
fn ordinary_phone_control_keeps_reverse_patch_and_webrtc_state_independent() {
    use crate::link::{PhoneAccountId, PhoneCallId, PhoneSource};
    let call = PhoneSource::new(
        PhoneAccountId::new("account").unwrap(),
        1,
        PhoneCallId::new([3; 16]).unwrap(),
        1,
        3,
    )
    .unwrap();
    let caller = PeerSignals::for_phone(call);
    let reply = caller.reply_target();
    assert!(caller.authenticate_phone());
    caller.set_reverse_phone_attachment(false);
    reply.close_webrtc_session();
    assert!(reply.webrtc_binding().is_none());
    assert!(reply.phone_authenticated() && reply.phone_media_allowed());

    let before = reply.regeneration_origin().expect("unmuted ordinary call");
    reply.toggle_caller_rx_mute();
    assert!(reply.rx_muted());
    assert!(!before.current());
    reply.toggle_caller_rx_mute();
    assert!(!reply.rx_muted());
    assert!(!before.current());
}

#[test]
fn attached_phone_destinations_receive_mix_minus_without_expanding_public_forwarding() {
    use crate::link::{PhoneAccountId, PhoneCallId, PhoneSource};

    const A: [f32; 4] = [0.125, -0.125, 0.125, -0.125];
    const B: [f32; 4] = [0.25, -0.25, -0.25, 0.25];
    const LOCAL: [f32; 4] = [0.0625, 0.0625, -0.0625, -0.0625];
    const LINK: [f32; 4] = [0.03125; 4];
    let queue = || LinkAudioQueue::new(960, 4).unwrap().into_endpoints();
    let source = |id: u8| {
        PhoneSource::new(
            PhoneAccountId::new("account").unwrap(),
            1,
            PhoneCallId::new([id; 16]).unwrap(),
            u64::from(id),
            u64::from(id),
        )
        .unwrap()
    };
    let read = |output: &mut LinkAudioConsumer| {
        let mut samples = [0.0; 4];
        output.read_span(&mut samples).map(|span| {
            assert_eq!(span.frames, samples.len());
            samples
        })
    };
    let active_input = |signals: PeerSignals, samples: [f32; 4]| {
        signals.publish_pcm();
        signals.set_radio_keyed(true);
        FiniteInput {
            signals,
            samples: samples.repeat(3_200).into(),
        }
    };
    let unattached = source(3);
    let unverified = PeerSignals::for_phone(unattached.clone());
    let reply = unverified.reply_target();
    let (writer, _) = queue();
    assert!(
        AudioPeer::for_phone(
            &unattached,
            &reply,
            Mode::phone(false),
            active_input(unverified, [0.5; 4]),
            writer,
            4,
        )
        .is_err()
    );

    let first = source(1);
    let first_signals = PeerSignals::for_phone(first.clone());
    let second_signals = PeerSignals::for_phone(source(2));
    assert!(first_signals.authenticate_phone());
    assert!(second_signals.authenticate_phone());
    let first_reply = first_signals.reply_target();
    let second_reply = second_signals.reply_target();
    for (reply, input) in [(first_reply, second_signals), (second_reply, first_signals)] {
        let (writer, _) = queue();
        assert!(matches!(
            AudioPeer::for_phone(
                &first,
                &reply,
                Mode::phone(false),
                active_input(input, A),
                writer,
                4,
            ),
            Err(AdmissionError::Invalid)
        ));
    }

    // Prove the already-supported forwarding mode before exercising local-only policy.
    for forward_public in [true, false] {
        let phone = |id, samples| {
            let source = source(id);
            let signals = PeerSignals::for_phone(source.clone());
            assert!(signals.authenticate_phone());
            let reply = signals.reply_target();
            let (writer, output) = queue();
            let peer = AudioPeer::for_phone(
                &source,
                &reply,
                Mode::phone(forward_public),
                active_input(signals, samples),
                writer,
                4,
            )
            .unwrap();
            (peer, output)
        };
        let (a, mut a_output) = phone(1, A);
        let (b, mut b_output) = phone(2, B);
        let (writer, mut linked_output) = queue();
        let link = AudioPeer::new(
            "200",
            Mode::TRANSCEIVE,
            FiniteInput {
                signals: PeerSignals::new(),
                samples: Default::default(),
            },
            writer,
            4,
            0,
        )
        .unwrap();
        let (mut graph, mut dispatcher) = LinkAudio::new(vec![a, b, link], 4).unwrap();
        let (mut node, _) = NodeController::new(
            ControllerSettings::default(),
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();

        graph
            .process(&mut node, false, &mut [0.0; 4], SourcePosition::default())
            .unwrap();
        dispatcher.dispatch(1);
        let phones_only = (read(&mut a_output), read(&mut b_output)) == (Some(B), Some(A));
        let both_callers = std::array::from_fn(|i| A[i] + B[i]);
        let public_phone_only = read(&mut linked_output) == forward_public.then_some(both_callers);

        let linked = &mut graph.peers[2].input;
        linked.samples = LINK.repeat(3_200).into();
        linked.signals.publish_pcm();
        linked.signals.set_radio_keyed(true);
        let mut local = LOCAL;
        let mut link_mix = [f32::NAN; 4];
        graph
            .process_with_branches(
                &mut node,
                true,
                &mut local,
                SourcePosition::default(),
                None,
                |mix| link_mix.copy_from_slice(mix),
            )
            .unwrap();
        assert_eq!(link_mix, std::array::from_fn(|i| A[i] + B[i] + LINK[i]));
        dispatcher.dispatch(1);
        let mixed_a = std::array::from_fn(|i| LOCAL[i] + LINK[i] + B[i]);
        let mixed_b = std::array::from_fn(|i| LOCAL[i] + LINK[i] + A[i]);
        let mixed_phones =
            (read(&mut a_output), read(&mut b_output)) == (Some(mixed_a), Some(mixed_b));
        let public_expected =
            std::array::from_fn(|i| LOCAL[i] + if forward_public { both_callers[i] } else { 0.0 });
        let public_mixed = read(&mut linked_output) == Some(public_expected);

        graph.peers[2]
            .input
            .signals
            .reply_target()
            .set_rx_muted(true);
        let mut local = LOCAL;
        graph
            .process_with_branches(
                &mut node,
                true,
                &mut local,
                SourcePosition::default(),
                None,
                |mix| link_mix.copy_from_slice(mix),
            )
            .unwrap();
        assert_eq!(link_mix, both_callers);
        dispatcher.dispatch(1);
        let muted_a = std::array::from_fn(|i| LOCAL[i] + B[i]);
        let muted_b = std::array::from_fn(|i| LOCAL[i] + A[i]);
        let muted_link =
            (read(&mut a_output), read(&mut b_output)) == (Some(muted_a), Some(muted_b));
        let public_receive_mute = read(&mut linked_output) == Some(public_expected);
        eprintln!(
            "PHONE_MIX_MINUS forward_public={forward_public} phones_only={phones_only} mixed_phones={mixed_phones} muted_link={muted_link} public_phone_only={public_phone_only} public_mixed={public_mixed} public_receive_mute={public_receive_mute}"
        );
        assert!(
            public_phone_only && public_mixed && public_receive_mute,
            "phone-to-phone audio must preserve public forwarding policy"
        );
        assert!(
            phones_only && mixed_phones && muted_link,
            "each attached caller must receive the other caller and eligible shared sources without its own PCM"
        );

        graph.peers[1].mode = Mode::LOCAL_MONITOR;
        let mut local = LOCAL;
        graph
            .process(&mut node, true, &mut local, SourcePosition::default())
            .unwrap();
        dispatcher.dispatch(1);
        assert!(
            graph.peers[1].active,
            "the monitor source must still be active"
        );
        let caller = read(&mut a_output) == Some(LOCAL);
        let monitor_quiet = read(&mut b_output).is_none();
        let public_expected =
            std::array::from_fn(|i| LOCAL[i] + if forward_public { A[i] } else { 0.0 });
        let public = read(&mut linked_output) == Some(public_expected);
        eprintln!(
            "PHONE_LOCAL_MONITOR forward_public={forward_public} caller={caller} monitor_quiet={monitor_quiet} public={public}"
        );
        assert!(
            caller && monitor_quiet && public,
            "an RF-only monitor must retain its ordinary media routing"
        );
    }
}

#[test]
fn authenticated_phone_hears_only_the_selected_network_group_member() {
    use crate::link::{PhoneAccountId, PhoneCallId, PhoneSource};
    use std::num::NonZeroUsize;

    struct ObservedPeer {
        input: FiniteInput,
        mix: Option<[f32; 4]>,
    }

    impl PeerInput for ObservedPeer {
        fn source_rate(&self) -> u32 {
            self.input.source_rate()
        }
        fn signals(&self) -> &PeerSignals {
            self.input.signals()
        }
        fn available(&self) -> u64 {
            self.input.available()
        }
        fn render(&mut self, samples: &mut [f32]) -> Option<usize> {
            self.input.render(samples)
        }
        fn observe_station_mix(&mut self, samples: &[f32], admitted: bool) {
            self.mix = admitted.then(|| samples.try_into().unwrap());
        }
    }

    let selection = GroupSelection::new();
    let first = NonZeroUsize::new(1).unwrap();
    let second = NonZeroUsize::new(2).unwrap();
    let queue = || LinkAudioQueue::new(960, 4).unwrap().into_endpoints();
    let empty = |signals| ObservedPeer {
        input: FiniteInput {
            signals,
            samples: Default::default(),
        },
        mix: None,
    };
    let link = |name, slot| {
        let (writer, _) = queue();
        AudioPeer::new(
            name,
            Mode::TRANSCEIVE,
            empty(PeerSignals::new()),
            writer,
            4,
            0,
        )
        .map(|peer| peer.with_group(selection.clone(), slot))
        .unwrap()
    };
    let phone = PhoneSource::new(
        PhoneAccountId::new("account").unwrap(),
        1,
        PhoneCallId::new([5; 16]).unwrap(),
        1,
        5,
    )
    .unwrap();
    let signals = PeerSignals::for_phone(phone.clone());
    assert!(signals.authenticate_phone());
    let reply = signals.reply_target();
    let (writer, mut output) = queue();
    let caller = AudioPeer::for_phone(
        &phone,
        &reply,
        Mode::phone(false),
        empty(signals),
        writer,
        4,
    )
    .unwrap();
    let (mut graph, mut dispatcher) =
        LinkAudio::new(vec![link("200", first), link("300", second), caller], 4).unwrap();
    let (mut node, _) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let mut playout = |graph: &mut LinkAudio<ObservedPeer>| {
        graph
            .process(&mut node, false, &mut [0.0; 4], SourcePosition::default())
            .unwrap();
        dispatcher.dispatch(1);
        let mut pcm = [0.0; 4];
        output.read_span(&mut pcm).map(|span| {
            assert_eq!(span.frames, pcm.len());
            pcm
        })
    };

    selection.publish_desired(Some(second));
    assert_eq!(playout(&mut graph), None);
    assert_eq!(selection.active(), Some(second));
    for (peer, level) in graph.peers[..2].iter_mut().zip([0.5, 0.25]) {
        peer.input.input.samples = vec![level; 12_512].into();
        peer.input.input.signals.publish_pcm();
        peer.input.input.signals.set_radio_keyed(true);
    }
    assert_eq!(playout(&mut graph), Some([0.25; 4]));
    assert_eq!(graph.peers[0].input.mix, None);
    assert_eq!(graph.peers[1].input.mix, Some([0.25; 4]));

    selection.publish_desired(Some(first));
    assert_eq!(playout(&mut graph), Some([0.25; 4]));
    assert_eq!(selection.active(), Some(second));
    for peer in &mut graph.peers[..2] {
        peer.input.input.signals.reply_target().set_rx_muted(true);
    }
    assert_eq!(playout(&mut graph), None);
    assert_eq!(selection.active(), Some(first));
    assert_eq!(graph.peers[0].input.mix, None);
    assert_eq!(graph.peers[1].input.mix, None);
    for peer in &mut graph.peers[..2] {
        peer.input.input.signals.reply_target().set_rx_muted(false);
    }
    assert_eq!(playout(&mut graph), Some([0.5; 4]));
    assert_eq!(graph.peers[0].input.mix, Some([0.5; 4]));
    assert_eq!(graph.peers[1].input.mix, None);
}

#[test]
fn outgoing_phone_claims_revoke_queued_pcm_independently() {
    let isolation = Arc::new(crate::link::MediaIsolation::default());
    let (writer, mut wire) = LinkAudioQueue::new(32, 4).unwrap().into_endpoints();
    let input = FiniteInput {
        signals: PeerSignals::new(),
        samples: Default::default(),
    };
    let peer = AudioPeer::new("200", Mode::TRANSCEIVE, input, writer, 4, 0).unwrap();
    let (audio, mut dispatcher) = LinkAudio::new(vec![peer], 4).unwrap();
    let mut audio = audio.with_media_isolation(&mut dispatcher, Arc::clone(&isolation));
    let (mut node, _) = NodeController::new(
        ControllerSettings {
            full_duplex: true,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();

    let mut mix = |value| {
        audio
            .process(&mut node, true, &mut [value; 4], SourcePosition::default())
            .unwrap()
    };
    mix(0.25);
    dispatcher.dispatch(1);
    mix(0.50);
    let first = isolation.hold().unwrap();
    let second = isolation.hold().unwrap();
    dispatcher.dispatch(1);
    assert_eq!(
        wire.read_at_isolation_epoch(&mut [0.0; 4], isolation.epoch()),
        4
    );
    drop(first);
    assert_eq!(isolation.epoch() & 1, 1);
    mix(0.75);
    dispatcher.dispatch(1);
    assert!(wire.peek_span().is_none());
    drop(second);
    mix(1.0);
    dispatcher.dispatch(1);
    let mut samples = [0.0; 4];
    assert_eq!(
        wire.read_at_isolation_epoch(&mut samples, isolation.epoch()),
        0
    );
    assert_eq!(samples, [1.0; 4]);
}

#[test]
fn remote_base_link_activity_remains_visible_before_transmit_muting() {
    let input = FiniteInput {
        signals: PeerSignals::new(),
        samples: [0.25; 4].into_iter().collect(),
    };
    input.signals.set_radio_keyed(true);
    input.signals.publish_pcm();
    let (writer, _reader) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let peer = AudioPeer::new("200", Mode::TRANSCEIVE, input, writer, 4, 0).unwrap();
    let (mut audio, _dispatcher) = LinkAudio::new(vec![peer], 4).unwrap();
    let (mut node, _control) = NodeController::new(
        ControllerSettings {
            full_duplex: false,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    assert!(!audio.peer_source_active());
    assert!(
        !audio
            .process(&mut node, true, &mut [0.0; 4], SourcePosition::default())
            .unwrap()
    );
    assert!(audio.peer_source_active());
    audio.peers[0].input.signals.end();
    audio
        .process(&mut node, false, &mut [0.0; 4], SourcePosition::default())
        .unwrap();
    assert!(!audio.peer_source_active());
}

#[test]
fn regeneration_replaces_rf_not_peer_program_or_parrot_capture() {
    let input = |samples: &[f32]| FiniteInput {
        signals: PeerSignals::new(),
        samples: samples.iter().copied().collect(),
    };
    let (writer, mut reader) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let peer = AudioPeer::new("200", Mode::TRANSCEIVE, input(&[]), writer, 4, 0).unwrap();
    let (audio, mut dispatcher) = LinkAudio::new(vec![peer], 4).unwrap();
    let mut audio = audio.with_regeneration(input(&[0.25, 0.0]));
    let (mut node, mut control) = NodeController::new(
        ControllerSettings {
            full_duplex: true,
            parrot_enabled: true,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let mut rf = [0.5; 4];
    audio
        .process(&mut node, true, &mut rf, SourcePosition::default())
        .unwrap();
    assert_eq!(rf, [0.25, 0.0, 0.5, 0.5]);
    dispatcher.dispatch(1);
    let mut remote = [0.0; 4];
    assert_eq!(reader.read(&mut remote), 0);
    assert_eq!(remote, [0.5; 4]);
    audio
        .process(&mut node, false, &mut [0.0], SourcePosition::default())
        .unwrap();
    assert_eq!(control.take_parrot_capture().unwrap().samples(), &[0.5; 4]);
    assert!(
        audio
            .process(&mut node, false, &mut [0.0; 5], SourcePosition::default())
            .is_err()
    );
}

#[test]
fn simplex_parrot_discards_local_capture_for_idle_links_and_calls() {
    use crate::{
        audio::{PcmRead, PcmStreamReader},
        controller::PreparedMedia,
        link::{PhoneAccountId, PhoneCallId, PhoneSource},
    };

    struct Recording {
        samples: [f32; 4],
        cursor: usize,
    }
    impl PcmStreamReader for Recording {
        fn start(&mut self) {
            self.cursor = 0;
        }

        fn render(&mut self, output: &mut [f32]) -> PcmRead {
            let remaining = &self.samples[self.cursor..];
            let count = output.len().min(remaining.len());
            output[..count].copy_from_slice(&remaining[..count]);
            self.cursor += count;
            if self.cursor == self.samples.len() {
                PcmRead::FinalSamples(count)
            } else {
                PcmRead::Samples(count)
            }
        }
    }

    let input = |signals| FiniteInput {
        signals,
        samples: Default::default(),
    };
    let output = || LinkAudioQueue::new(32, 4).unwrap().into_endpoints().0;
    let direct = AudioPeer::new(
        "200",
        Mode::MONITOR,
        input(PeerSignals::new()),
        output(),
        4,
        0,
    )
    .unwrap();
    let phone = PhoneSource::new(
        PhoneAccountId::new("account").unwrap(),
        1,
        PhoneCallId::new([5; 16]).unwrap(),
        1,
        5,
    )
    .unwrap();
    let signals = PeerSignals::for_phone(phone.clone());
    assert!(signals.authenticate_phone());
    let reply = signals.reply_target();
    let caller = AudioPeer::for_phone(
        &phone,
        &reply,
        Mode::phone(false),
        input(signals),
        output(),
        4,
    )
    .unwrap();
    let (mut direct, _) = LinkAudio::new(vec![direct], 4).unwrap();
    let (mut call, _) = LinkAudio::new(vec![caller], 4).unwrap();
    let phone_activity = Arc::new(crate::link::MediaIsolation::default());
    let (disconnected, _) = LinkAudio::new(vec![], 4).unwrap();
    let mut disconnected = disconnected.with_phone_activity(Arc::clone(&phone_activity));
    let (mut node, mut control) = NodeController::new(
        ControllerSettings {
            parrot_enabled: true,
            parrot_unlinked_only: true,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let mut tick = |graph: &mut LinkAudio<FiniteInput>, receiving| {
        let mut local = [if receiving { 0.25 } else { 0.0 }; 4];
        assert!(
            !graph
                .process(&mut node, receiving, &mut local, SourcePosition::default())
                .unwrap()
        );
        assert_eq!(local, [0.0; 4]);
    };
    for external in [&mut direct, &mut call] {
        tick(&mut disconnected, true);
        tick(&mut disconnected, false);
        tick(external, true);
        tick(external, false);
        assert!(control.take_parrot_capture().is_none());
        tick(&mut disconnected, false);
    }
    let dialing = phone_activity.hold().unwrap();
    let incoming = phone_activity.hold().unwrap();
    tick(&mut disconnected, true);
    tick(&mut disconnected, false);
    assert!(control.take_parrot_capture().is_none());
    drop(dialing);
    tick(&mut disconnected, true);
    tick(&mut disconnected, false);
    assert!(control.take_parrot_capture().is_none());
    drop(incoming);
    tick(&mut disconnected, false);
    tick(&mut disconnected, true);
    tick(&mut disconnected, false);
    let capture = control.take_parrot_capture().unwrap();
    assert_eq!(capture.samples(), &[0.25; 4]);
    control.recycle_parrot_capture(capture);

    // A phone can be retired before its audio endpoint is reclaimed.
    call.peers[0].input.signals.end();
    tick(&mut call, true);
    tick(&mut call, false);
    let capture = control.take_parrot_capture().unwrap();
    assert_eq!(capture.samples(), &[0.25; 4]);
    control.recycle_parrot_capture(capture);

    let signals = PeerSignals::for_webrtc(uuid::Uuid::from_u128(1));
    let (writer, mut listener) = LinkAudioQueue::new(32, 4).unwrap().into_endpoints();
    let observer = AudioPeer::for_application(
        &signals.reply_target(),
        false,
        Arc::new(AtomicBool::new(true)),
        input(signals),
        writer,
        4,
    )
    .unwrap();
    let (mut application, mut dispatcher) = LinkAudio::new(vec![observer], 4).unwrap();
    tick(&mut application, true);
    dispatcher.dispatch(1);
    tick(&mut application, false);
    dispatcher.dispatch(1);
    while listener.read_span(&mut [0.0; 4]).is_some() {}

    // The observer is neither an external RF link nor a phone call. It can
    // remain attached while the station plays the recording locally.
    let capture = control.take_parrot_capture().unwrap();
    let samples = capture.samples().try_into().unwrap();
    control.recycle_parrot_capture(capture);
    assert!(
        control.queue_prepared_parrot(PreparedMedia::new_parrot_stream(
            None,
            Box::new(Recording { samples, cursor: 0 }),
        ))
    );
    let mut rf = [0.0; 4];
    assert!(
        application
            .process(&mut node, false, &mut rf, SourcePosition::default())
            .unwrap()
    );
    assert_eq!(rf, [0.25; 4]);
    dispatcher.dispatch(1);
    assert!(listener.read_span(&mut [0.0; 4]).is_none());
}

#[test]
fn isolated_phone_programme_cannot_replay_after_its_claim_ends() {
    use crate::{
        audio::{PcmRead, PcmStreamReader},
        controller::{ControllerControl, PreparedMedia},
        link::MediaIsolation,
        media::PreparedAudio,
    };

    struct Recording {
        audio: PreparedAudio,
        cursor: usize,
    }
    impl PcmStreamReader for Recording {
        fn start(&mut self) {
            self.cursor = 0;
        }

        fn render(&mut self, output: &mut [f32]) -> PcmRead {
            let remaining = &self.audio.samples()[self.cursor..];
            let count = output.len().min(remaining.len());
            output[..count].copy_from_slice(&remaining[..count]);
            self.cursor += count;
            if count == remaining.len() {
                PcmRead::FinalSamples(count)
            } else {
                PcmRead::Samples(count)
            }
        }
    }

    fn prepare_capture(control: &mut ControllerControl) -> bool {
        let Some(clip) = control.take_parrot_capture() else {
            return false;
        };
        let audio = PreparedAudio::new(48_000, clip.samples().to_vec()).unwrap();
        control.recycle_parrot_capture(clip);
        assert!(
            control.queue_prepared_parrot(PreparedMedia::new_parrot_stream(
                None,
                Box::new(Recording { audio, cursor: 0 }),
            ))
        );
        true
    }

    let isolation = Arc::new(MediaIsolation::default());
    let (output, mut remote) = LinkAudioQueue::new(32, 4).unwrap().into_endpoints();
    let input = FiniteInput {
        signals: PeerSignals::new(),
        samples: Default::default(),
    };
    let direct = AudioPeer::new("200", Mode::TRANSCEIVE, input, output, 4, 0).unwrap();
    let (graph, mut dispatch) = LinkAudio::new(vec![direct], 4).unwrap();
    let mut graph = graph.with_media_isolation(&mut dispatch, Arc::clone(&isolation));
    let (mut node, mut control) = NodeController::new(
        ControllerSettings {
            full_duplex: true,
            parrot_enabled: true,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let mut tick = |receiving, level| {
        let mut station = [level; 4];
        graph
            .process(
                &mut node,
                receiving,
                &mut station,
                SourcePosition::default(),
            )
            .unwrap();
        dispatch.dispatch(1);
        let mut peer = [0.0; 4];
        remote.read_at_isolation_epoch(&mut peer, isolation.epoch());
        (station, peer)
    };

    tick(true, 0.25);
    tick(false, 0.0);
    assert!(
        prepare_capture(&mut control),
        "ordinary parrot must capture"
    );
    assert_eq!(
        tick(false, 0.0),
        ([0.25; 4], [0.25; 4]),
        "ordinary parrot must replay"
    );
    control.reclaim().for_each(drop);

    // Start a burst in the normal epoch and put unique RF programme on the isolated call.
    tick(true, 0.125);
    let claim = isolation.hold().unwrap();
    let (_, peer) = tick(true, 0.875);
    assert_eq!(peer, [0.0; 4], "the live isolation gate must work");
    tick(false, 0.0);
    // Exercise the off-audio copy and queue before the call drops its claim.
    let captured = prepare_capture(&mut control);
    drop(claim);
    let leaked = (0..3).any(|_| {
        let (station, peer) = tick(false, 0.0);
        station
            .into_iter()
            .chain(peer)
            .any(|sample| sample == 0.875)
    });
    eprintln!(
        "A5_PARROT_ISOLATION ordinary_replay=true live_isolation=true captured={captured} private_replay={leaked}"
    );
    assert!(
        !leaked,
        "station parrot replay exposed isolated telephone-call programme"
    );
}

#[test]
fn configured_message_broadcast_obeys_destination_and_peer_mode() {
    use crate::controller::{MorseSettings, PlaybackDestination, PlaybackPolicy, PreparedMedia};
    for (destination, mode, expected) in [
        (PlaybackDestination::Local, Mode::TRANSCEIVE, false),
        (PlaybackDestination::LocalAndLinks, Mode::TRANSCEIVE, true),
        (PlaybackDestination::LocalAndLinks, Mode::MONITOR, false),
        (PlaybackDestination::Peers, Mode::TRANSCEIVE, true),
        (PlaybackDestination::Peers, Mode::MONITOR, false),
    ] {
        let (mut peer, _, mut output) = peer_with_kerchunk("200", 4, 0);
        peer.mode = mode;
        let (mut links, mut dispatcher) = LinkAudio::new(vec![peer], 4).unwrap();
        let (mut controller, mut control) = NodeController::new(
            ControllerSettings::default(),
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();
        controller.process_audio(false, false, &[], &mut [0.0; 12_000]);
        assert!(
            control.queue_prepared_status(
                PreparedMedia::new(Some(vec![0.25; 4]), "E", MorseSettings::default())
                    .unwrap()
                    .with_playback_policy(PlaybackPolicy {
                        destination,
                        ..Default::default()
                    })
            )
        );
        let mut rf = [0.0; 4];
        let keyed = links
            .process(&mut controller, false, &mut rf, SourcePosition::default())
            .unwrap();
        if destination == PlaybackDestination::Peers {
            assert!(!keyed);
            assert_eq!(rf, [0.0; 4]);
        } else {
            assert_eq!(rf, [0.25; 4]);
        }
        dispatcher.dispatch(1);
        let mut remote = [0.0; 4];
        assert_eq!(output.read_span(&mut remote).is_some(), expected);
        assert_eq!(remote, if expected { [0.25; 4] } else { [0.0; 4] });
    }
}

#[test]
fn configured_message_suppression_drains_peers_without_negative_mix_minus() {
    verify_message_suppression(false);
}

#[test]
fn message_suppression_keeps_isolated_and_local_only_phone_mix_minus_silent() {
    verify_message_suppression(true);
}

fn verify_message_suppression(with_phone_patch: bool) {
    use crate::controller::{MorseSettings, PlaybackPolicy, PreparedMedia};
    let mut peers = Vec::new();
    let mut readers = Vec::new();
    for (name, sample) in [("200", 0.1), ("300", 0.2)] {
        let signals = PeerSignals::new();
        signals.publish_pcm();
        signals.set_radio_keyed(true);
        let (writer, reader) = LinkAudioQueue::new(4, 64).unwrap().into_endpoints();
        peers.push(
            AudioPeer::new(
                name,
                Mode::TRANSCEIVE,
                FiniteInput {
                    signals,
                    samples: std::iter::repeat_n(sample, 12_480).collect(),
                },
                writer,
                4,
                0,
            )
            .unwrap(),
        );
        readers.push(reader);
    }
    if with_phone_patch {
        use crate::link::{PhoneAccountId, PhoneCallId, PhoneSource};

        for (id, forward, isolate) in [(1, true, true), (2, false, false)] {
            let source = PhoneSource::new(
                PhoneAccountId::new("account").unwrap(),
                1,
                PhoneCallId::new([id; 16]).unwrap(),
                u64::from(id),
                u64::from(id),
            )
            .unwrap();
            let signals = PeerSignals::for_phone(source.clone());
            assert!(signals.authenticate_phone());
            let reply = signals.reply_target();
            signals.publish_pcm();
            signals.set_radio_keyed(true);
            let (writer, reader) = LinkAudioQueue::new(4, 64).unwrap().into_endpoints();
            peers.push(
                AudioPeer::for_phone(
                    &source,
                    &reply,
                    Mode::phone(forward),
                    FiniteInput {
                        signals,
                        samples: std::iter::repeat_n(0.25, 12_480).collect(),
                    },
                    writer,
                    4,
                )
                .unwrap()
                .with_phone_policy(isolate, false, Arc::new(AtomicBool::new(true))),
            );
            readers.push(reader);
        }
    }
    let (mut links, mut dispatcher) = LinkAudio::new(peers, 4).unwrap();
    let (mut controller, mut control) = NodeController::new(
        ControllerSettings {
            full_duplex: true,
            telemetry_duck_db: 0,
            ..Default::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    controller.process_audio(false, false, &[], &mut [0.0; 12_000]);
    assert!(
        control.queue_prepared_status(
            PreparedMedia::new(Some(vec![0.75; 48]), "E", MorseSettings::default())
                .unwrap()
                .with_playback_policy(PlaybackPolicy {
                    repeat_during_playback: false,
                    ..Default::default()
                })
        )
    );
    controller.process_audio(false, false, &[], &mut [0.0]);
    links
        .process(
            &mut controller,
            true,
            &mut [0.3; 4],
            SourcePosition::default(),
        )
        .unwrap();
    dispatcher.dispatch(1);
    for reader in &mut readers {
        let mut remote = [0.0; 4];
        assert!(reader.read_span(&mut remote).is_some());
        assert_eq!(
            remote, [0.0; 4],
            "suppressed own contribution must not be subtracted"
        );
    }
    assert!(
        links
            .peers
            .iter()
            .all(|peer| peer.input.samples.len() == 12_476 && peer.active)
    );
}

#[test]
fn egress_dispatch_notifies_receive_only_activity_without_echoing_pcm() {
    let (mut peer, signals, mut output) = peer_with_kerchunk("200", 960, 0);
    peer.mode = Mode::MONITOR;
    let (mut links, mut dispatcher) = LinkAudio::new(vec![peer], 960).unwrap();
    let (mut controller, _) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    signals.set_radio_keyed(true);
    let mut notified = Vec::new();
    links
        .process(
            &mut controller,
            false,
            &mut [0.0; 960],
            SourcePosition::default(),
        )
        .unwrap();
    dispatcher.dispatch_batch(1, |index| notified.push(index));
    assert_eq!(
        notified,
        [0],
        "inbound activity must wake its idle serialized owner"
    );
    assert!(
        output.read_span(&mut [0.0; 960]).is_none(),
        "an activity wake must not echo input"
    );
    links
        .process(
            &mut controller,
            false,
            &mut [0.0; 960],
            SourcePosition::default(),
        )
        .unwrap();
    dispatcher.dispatch_batch(1, |index| notified.push(index));
    assert_eq!(
        notified,
        [0],
        "unchanged activity must not poll an idle owner"
    );
}

#[test]
fn egress_batched_mix_minus_preserves_routes() {
    use crate::audio::AudioSpan;
    let (mut full, _, _full_output) = peer_with_kerchunk("200", 4, 0);
    let (healthy, _, mut output) = peer_with_kerchunk("300", 4, 0);
    full.outbound
        .as_mut()
        .unwrap()
        .write(AudioSpan::default(), &[0.9; 4]);
    let (mut links, mut dispatcher) = LinkAudio::new(vec![full, healthy], 4).unwrap();
    let (mut controller, _) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let source = SourcePosition {
        generation: 8,
        sample: 500,
        ..SourcePosition::default()
    };
    links
        .process(&mut controller, true, &mut [0.25; 2], source)
        .unwrap();
    assert_eq!(dispatcher.dispatch_batch(0, |_| {}).destinations, 0);
    let mut notified = Vec::new();
    let first = dispatcher.dispatch_batch(1, |index| notified.push(index));
    assert_eq!(
        (first.destinations, first.completed_blocks, first.pending),
        (1, 0, true)
    );
    assert!(
        notified.is_empty(),
        "a full peer does not claim accepted audio"
    );
    links
        .process(
            &mut controller,
            true,
            &mut [0.5; 2],
            SourcePosition {
                sample: 502,
                ..source
            },
        )
        .unwrap();
    links
        .process(
            &mut controller,
            true,
            &mut [0.75; 2],
            SourcePosition {
                sample: 504,
                ..source
            },
        )
        .unwrap();
    assert_eq!(
        links.status().dropped_blocks(),
        1,
        "partial dispatch cannot recycle its block early"
    );
    let second = dispatcher.dispatch_batch(1, |index| notified.push(index));
    assert_eq!((second.destinations, second.completed_blocks), (1, 1));
    assert_eq!(notified, [1]);
    let mut received = [0.0; 4];
    let span = output.read_span(&mut received).unwrap();
    assert_eq!(
        (span.frames, span.span.generation, span.span.source_start),
        (2, 8, 500)
    );
    assert_eq!(&received[..2], &[0.25; 2]);
    assert_eq!(dispatcher.dispatch_batch(2, |_| {}).completed_blocks, 1);
    assert_eq!(
        output.read_span(&mut received).unwrap().span.source_start,
        502
    );
    assert_eq!(&received[..2], &[0.5; 2]);
    assert!(!dispatcher.dispatch_batch(1, |_| {}).pending);
    links
        .process(
            &mut controller,
            true,
            &mut [0.6; 2],
            SourcePosition {
                sample: 506,
                ..source
            },
        )
        .unwrap();
    dispatcher.dispatch_batch(2, |_| {});
    let after_drop = output.read_span(&mut received).unwrap();
    assert_eq!(
        (after_drop.span.source_start, after_drop.span.burst),
        (506, 1)
    );
    links
        .process(
            &mut controller,
            false,
            &mut [0.0],
            SourcePosition {
                sample: 508,
                ..source
            },
        )
        .unwrap();
    assert_eq!(
        dispatcher.dispatch_batch(1, |_| {}).destinations,
        1,
        "disabled peers consume the batch budget too"
    );
    dispatcher.dispatch_batch(1, |_| {});
    assert!(output.read_span(&mut received).is_none());
    links
        .process(
            &mut controller,
            true,
            &mut [0.7],
            SourcePosition {
                generation: 9,
                sample: 509,
                ..source
            },
        )
        .unwrap();
    dispatcher.dispatch_batch(2, |_| {});
    let next_burst = output.read_span(&mut received).unwrap();
    assert_eq!(
        (
            next_burst.span.generation,
            next_burst.span.source_start,
            next_burst.span.burst
        ),
        (9, 509, 2)
    );
}

struct Input {
    signals: Arc<PeerSignals>,
}

impl PeerInput for Input {
    fn source_rate(&self) -> u32 {
        48_000
    }

    fn signals(&self) -> &PeerSignals {
        &self.signals
    }

    fn available(&self) -> u64 {
        0
    }

    fn render(&mut self, output: &mut [f32]) -> Option<usize> {
        output.fill(0.0);
        None
    }
}

fn peer(name: &str, maximum: usize) -> (AudioPeer<Input>, Arc<PeerSignals>) {
    let (peer, signals, _) = peer_with_kerchunk(name, maximum, 0);
    (peer, signals)
}

fn peer_with_kerchunk(
    name: &str,
    maximum: usize,
    kerchunk_ms: u32,
) -> (AudioPeer<Input>, Arc<PeerSignals>, LinkAudioConsumer) {
    let (outbound, inbound) = LinkAudioQueue::new(maximum.max(1), 64)
        .unwrap()
        .into_endpoints();
    let signals = Arc::new(PeerSignals::new());
    (
        AudioPeer::new(
            name,
            Mode::TRANSCEIVE,
            Input {
                signals: Arc::clone(&signals),
            },
            outbound,
            maximum,
            kerchunk_ms,
        )
        .unwrap(),
        signals,
        inbound,
    )
}

#[test]
fn peer_replies_wait_for_origin_and_route_each_sample_without_local_ptt() {
    use crate::controller::{MorseSettings, PreparedMedia};
    let (mut first, first_signal, mut first_output) = peer_with_kerchunk("200", 8, 0);
    first.mode = Mode::MONITOR;
    let (second, second_signal, mut second_output) = peer_with_kerchunk("300", 8, 0);
    let selection = GroupSelection::new();
    let second = second.with_group(selection, std::num::NonZeroUsize::new(1).unwrap());
    let (mut links, mut dispatcher) = LinkAudio::new(vec![first, second], 8).unwrap();
    let (mut controller, mut control) = NodeController::new(
        ControllerSettings {
            hang_ms: 0,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    for (signal, value) in [(&first_signal, 0.2), (&second_signal, 0.4)] {
        let media = PreparedMedia::new(Some(vec![value; 2]), "", MorseSettings::default())
            .unwrap()
            .reply_to(Some(signal.reply_target()));
        assert!(control.queue_prepared_status(media));
    }
    first_signal.set_radio_keyed(true);
    links
        .process(
            &mut controller,
            false,
            &mut [0.0],
            crate::link::SourcePosition::default(),
        )
        .unwrap();
    dispatcher.dispatch(1);
    assert_eq!(first_output.read(&mut [0.0]), 1);
    assert_eq!(second_output.read(&mut [0.0]), 1);
    first_signal.set_radio_keyed(false);
    let mut radio = [0.0; 8];
    assert!(
        !links
            .process(
                &mut controller,
                false,
                &mut radio,
                crate::link::SourcePosition::default()
            )
            .unwrap()
    );
    dispatcher.dispatch(1);
    assert_eq!(radio, [0.0; 8]);
    let mut first_pcm = [0.0; 8];
    let mut second_pcm = [0.0; 8];
    assert_eq!(first_output.read(&mut first_pcm), 0);
    assert_eq!(second_output.read(&mut second_pcm), 0);
    assert_eq!(first_pcm, [0.2, 0.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!(second_pcm, [0.0, 0.0, 0.4, 0.4, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!(control.reclaim().count(), 2);
}

#[test]
fn ended_peer_reply_never_reaches_same_number_replacement() {
    use crate::controller::{MorseSettings, PreparedMedia};
    let old = PeerSignals::new();
    let media = PreparedMedia::new(Some(vec![0.4]), "", MorseSettings::default())
        .unwrap()
        .reply_to(Some(old.reply_target()));
    old.end();
    let (replacement, _, mut output) = peer_with_kerchunk("200", 1, 0);
    let (mut links, mut dispatcher) = LinkAudio::new(vec![replacement], 1).unwrap();
    let (mut controller, mut control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    assert!(control.queue_prepared_status(media));
    assert!(
        !links
            .process(
                &mut controller,
                false,
                &mut [0.0],
                crate::link::SourcePosition::default()
            )
            .unwrap()
    );
    dispatcher.dispatch(1);
    assert_eq!(output.read(&mut [0.0]), 1);
    assert_eq!(control.reclaim().count(), 1);
}

#[test]
fn addressed_reply_waits_for_local_receive_and_keeps_monitor_routes_scoped() {
    use crate::controller::{MorseSettings, PreparedMedia};
    for fallback in [false, true] {
        let (mut peer, signal, mut output) = peer_with_kerchunk("200", 4, 0);
        if fallback {
            peer = peer.with_group(
                GroupSelection::new(),
                std::num::NonZeroUsize::new(1).unwrap(),
            );
        } else {
            peer.mode = Mode::MONITOR;
        }
        let (mut links, mut dispatcher) = LinkAudio::new(vec![peer], 4).unwrap();
        let (mut controller, mut control) = NodeController::new(
            ControllerSettings {
                full_duplex: false,
                ..ControllerSettings::default()
            },
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();
        let media = PreparedMedia::new(Some(vec![0.4; 2]), "E", MorseSettings::default())
            .unwrap()
            .reply_to(Some(signal.reply_target()));
        assert!(control.queue_prepared_status(media));
        let mut radio = [0.7; 4];
        assert!(
            !links
                .process(
                    &mut controller,
                    true,
                    &mut radio,
                    crate::link::SourcePosition::default()
                )
                .unwrap()
        );
        dispatcher.dispatch(1);
        let mut sent = [0.0; 4];
        assert_eq!(output.read(&mut sent), 4);
        assert_eq!(sent, [0.0; 4]);
        assert_eq!(radio, [0.0; 4]);
        assert_eq!(control.reclaim().count(), 0, "the reply waits for unkey");
        assert!(
            !links
                .process(
                    &mut controller,
                    false,
                    &mut radio,
                    crate::link::SourcePosition::default()
                )
                .unwrap()
        );
        dispatcher.dispatch(1);
        assert_eq!(output.read(&mut sent), 0);
        assert_eq!(sent, [0.4, 0.4, 0.0, 0.0]);
        assert_eq!(radio, [0.0; 4]);
        assert_eq!(control.reclaim().count(), 1);
    }
}

#[test]
fn preparation_and_empty_graph_reject_invalid_shapes_without_dispatch() {
    for (name, maximum) in [("bad", 1), ("200", 0)] {
        let (outbound, _) = LinkAudioQueue::new(1, 64).unwrap().into_endpoints();
        assert!(
            AudioPeer::new(
                name,
                Mode::TRANSCEIVE,
                Input {
                    signals: Arc::new(PeerSignals::new()),
                },
                outbound,
                maximum,
                0,
            )
            .is_err()
        );
    }

    assert!(LinkAudio::<Input>::new(vec![], 0).is_err());
    let (undersized, _) = peer("200", 1);
    assert!(LinkAudio::new(vec![undersized], 2).is_err());

    let (mut empty, mut dispatcher) = LinkAudio::<Input>::new(vec![], 1).unwrap();
    let (mut controller, _) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let status = empty.status();
    assert_eq!(status.last_keyed(), None);
    assert!(
        !empty
            .process(
                &mut controller,
                false,
                &mut [],
                crate::link::SourcePosition::default()
            )
            .unwrap()
    );
    assert!(
        !empty
            .process(
                &mut controller,
                false,
                &mut [0.0],
                crate::link::SourcePosition::default()
            )
            .unwrap()
    );
    assert_eq!(dispatcher.dispatch(1), 0);

    let (prepared, _) = peer("200", 1);
    let (mut links, _) = LinkAudio::new(vec![prepared], 1).unwrap();
    assert!(
        links
            .process(
                &mut controller,
                false,
                &mut [0.0, 0.0],
                crate::link::SourcePosition::default()
            )
            .is_err()
    );
}

#[test]
fn an_undersized_observation_span_leaves_radio_playout_unchanged() {
    let prepare = || {
        let (graph, _) = LinkAudio::<Input>::new(vec![], 4).unwrap();
        let (controller, _) = NodeController::new(
            ControllerSettings {
                full_duplex: true,
                ..ControllerSettings::default()
            },
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();
        (graph, controller)
    };
    let source = SourcePosition::default();
    let (mut graph, mut controller) = prepare();
    let received = [0.125; 4];
    let mut expected = received;
    let keyed = graph
        .process(&mut controller, true, &mut expected, source)
        .unwrap();
    assert!(keyed);

    for shorter_span in (0..6).map(Some).chain([None]) {
        let (mut graph, mut controller) = prepare();
        let mut lengths = [4; 6];
        if let Some(index) = shorter_span {
            lengths[index] = 3;
        }
        let mut scratch = [[-0.25; 4]; 6];
        let [
            station,
            voice,
            telemetry_input,
            telemetry,
            text,
            regeneration,
        ] = &mut scratch;
        let mut preserve_timing = true;
        let observations = crate::controller::LocalTransmitBranches {
            station_input: &mut station[..lengths[0]],
            voice: &mut voice[..lengths[1]],
            public_telemetry_input: &mut telemetry_input[..lengths[2]],
            public_telemetry: &mut telemetry[..lengths[3]],
            incoming_text: &mut text[..lengths[4]],
            regeneration: &mut regeneration[..lengths[5]],
            preserve_timing: &mut preserve_timing,
        };
        let mut audio = received;
        let observed_key = graph
            .process_with_branches(
                &mut controller,
                true,
                &mut audio,
                source,
                Some(observations),
                |_| {},
            )
            .unwrap();
        assert_eq!(observed_key, keyed);
        assert_eq!(audio, expected);
        if shorter_span.is_some() {
            assert_eq!(scratch, [[-0.25; 4]; 6]);
            assert!(preserve_timing);
        } else {
            assert_eq!(scratch[0], received);
        }
    }
}

#[test]
fn grouped_member_selection_and_last_keyed_status_follow_callback_edges() {
    let selection = GroupSelection::new();
    let slot = std::num::NonZeroUsize::new(1).unwrap();
    selection.publish_desired(Some(slot));
    let (prepared, signals) = peer("200", 1);
    let member = GroupMemberSelection::new("primary", slot, selection);
    assert_eq!(member.label(), "primary");
    assert_eq!(member.slot(), slot);
    let prepared = prepared.with_group_member(member);
    let (mut links, _) = LinkAudio::new(vec![prepared], 1).unwrap();
    let status = links.status();
    let (mut controller, _) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    assert_eq!(status.last_keyed(), None);
    links
        .process(
            &mut controller,
            false,
            &mut [0.0],
            crate::link::SourcePosition::default(),
        )
        .unwrap();
    links
        .process(
            &mut controller,
            false,
            &mut [0.0],
            crate::link::SourcePosition::default(),
        )
        .unwrap();
    signals.set_radio_keyed(true);
    links
        .process(
            &mut controller,
            false,
            &mut [0.0],
            crate::link::SourcePosition::default(),
        )
        .unwrap();
    assert_eq!(status.last_keyed(), Some("200"));
}

#[test]
fn link_interrupts_speech_on_its_own_first_non_kerchunk_sample() {
    use crate::controller::{MorseSettings, PreparedMedia};
    let (peer, signal, _outbound) = peer_with_kerchunk("200", 64, 1);
    let (mut links, _) = LinkAudio::new(vec![peer], 64).unwrap();
    let (mut controller, mut control) = NodeController::new(
        ControllerSettings {
            telemetry_duck_db: 0,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    controller.process_audio(false, false, &[], &mut [0.0; 12_000]);
    let spoken = PreparedMedia::new(Some(vec![0.5; 128]), "E", MorseSettings::default()).unwrap();
    assert!(control.queue_prepared_status(spoken));
    let mut render = |pcm: &mut [f32]| {
        links
            .process(&mut controller, false, pcm, SourcePosition::default())
            .unwrap();
    };
    let mut sample = [0.0];
    render(&mut sample);
    assert_eq!(sample, [0.5]);
    signal.set_radio_keyed(true);
    let mut short = [0.0; 48];
    render(&mut short);
    assert_eq!(short, [0.5; 48]);
    signal.set_radio_keyed(false);
    render(&mut sample);
    assert_eq!(sample, [0.5]);
    signal.set_radio_keyed(true);
    let mut long = [0.0; 50];
    render(&mut long);
    assert_eq!(&long[..48], &[0.5; 48]);
    assert_eq!(long[48], 0.0);
    assert!(long[49] > 0.0 && long[49] < 0.5);
}

#[test]
fn short_and_long_link_bursts_apply_kerchunk_limit() {
    for (frames, expect_courtesy) in [(1, false), (4_801, true)] {
        let (prepared, signals, mut outbound) = peer_with_kerchunk("200", 4_802, 100);
        let (mut links, _) = LinkAudio::new(vec![prepared], 4_802).unwrap();
        let courtesy = CourtesySettings {
            link: Some(
                crate::controller::PreparedMedia::new(
                    Some(vec![0.5]),
                    "",
                    crate::controller::MorseSettings::default(),
                )
                .unwrap(),
            ),
            ..CourtesySettings::default()
        };
        let (mut controller, _) = NodeController::new(
            ControllerSettings {
                courtesy_delay_ms: 0,
                hang_ms: 100,
                ..ControllerSettings::default()
            },
            vec![],
            vec![],
            courtesy,
        )
        .unwrap();

        signals.set_radio_keyed(true);
        links
            .process(
                &mut controller,
                false,
                &mut vec![0.0; frames],
                crate::link::SourcePosition::default(),
            )
            .unwrap();
        signals.set_radio_keyed(false);
        let mut output = [0.0];
        let keyed = links
            .process(
                &mut controller,
                false,
                &mut output,
                crate::link::SourcePosition::default(),
            )
            .unwrap();
        assert_eq!(keyed, expect_courtesy, "a link kerchunk has no hang");
        assert_eq!(outbound.read(&mut [0.0]), 1);
        assert_eq!(output[0] == 0.5, expect_courtesy);
    }
}

#[test]
fn ended_peer_cannot_hold_ptt_or_remain_a_dispatch_destination() {
    for was_active in [false, true] {
        let (prepared, signals, mut outbound) = peer_with_kerchunk("201", 1, 0);
        let (mut links, mut dispatcher) = LinkAudio::new(vec![prepared], 1).unwrap();
        let (mut controller, _) = NodeController::new(
            ControllerSettings {
                hang_ms: 0,
                ..ControllerSettings::default()
            },
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();
        signals.set_radio_keyed(true);
        if was_active {
            assert!(
                links
                    .process(
                        &mut controller,
                        false,
                        &mut [0.0],
                        SourcePosition::default()
                    )
                    .unwrap()
            );
            assert_eq!(links.active_count(), 1);
        }
        signals.end();
        // An in-flight source read may publish its old key after control ends it.
        signals.set_radio_keyed(true);
        let keyed = links
            .process(
                &mut controller,
                false,
                &mut [0.0],
                SourcePosition::default(),
            )
            .unwrap();
        assert_eq!(links.active_count(), 0);
        assert!(!keyed, "an ended peer must not hold a silent carrier");
        assert_eq!(dispatcher.dispatch(1), 1);
        let mut output = [1.0];
        assert_eq!(outbound.read(&mut output), 1);
        assert_eq!(output, [0.0]);
    }
}

#[test]
fn operator_mute_drains_each_input_and_gates_its_pcm_and_key_only() {
    struct Wave {
        signals: PeerSignals,
        level: f32,
        samples: usize,
    }
    impl PeerInput for Wave {
        fn signals(&self) -> &PeerSignals {
            &self.signals
        }
        fn source_rate(&self) -> u32 {
            48000
        }
        fn available(&self) -> u64 {
            12480
        }
        fn render(&mut self, output: &mut [f32]) -> Option<usize> {
            self.samples += output.len();
            output.fill(self.level);
            Some(output.len())
        }
    }
    let mut peers = vec![];
    let mut tokens = vec![];
    for (name, level) in [("2000", 0.25), ("3000", 0.5)] {
        let sig = PeerSignals::new();
        sig.publish_pcm();
        sig.set_radio_keyed(true);
        tokens.push(sig.reply_target());
        let (w, _r) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
        peers.push(
            AudioPeer::new(
                name,
                Mode::TRANSCEIVE,
                Wave {
                    signals: sig,
                    level,
                    samples: 0,
                },
                w,
                960,
                0,
            )
            .unwrap(),
        );
    }
    let (mut mixer, _) = LinkAudio::new(peers, 960).unwrap();
    let (mut controller, _) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    for (a, b, level) in [(true, true, 0.0), (true, false, 0.5), (false, true, 0.25)] {
        tokens[0].set_rx_muted(a);
        tokens[1].set_rx_muted(b);
        let mut audio = [0.0; 96];
        let ptt = mixer
            .process(
                &mut controller,
                false,
                &mut audio,
                SourcePosition::default(),
            )
            .unwrap();
        assert_eq!(ptt, !(a && b));
        assert!(audio.iter().all(|&x| x == level));
        assert!(tokens.iter().all(|t| t.active()), "raw qualifier survives");
    }
    assert!(mixer.peers.iter().all(|p| p.input.samples == 288));
}

#[test]
fn application_audio_requires_the_live_reply_from_its_own_input() {
    let first = Arc::new(PeerSignals::for_webrtc(uuid::Uuid::from_u128(1)));
    let second = Arc::new(PeerSignals::for_webrtc(uuid::Uuid::from_u128(2)));
    let direct = Arc::new(PeerSignals::new());
    let retired = Arc::new(PeerSignals::for_webrtc(uuid::Uuid::from_u128(3)));
    let retired_reply = retired.reply_target();
    retired.end();

    for (reply, signals) in [
        (retired_reply, retired),
        (direct.reply_target(), direct),
        (first.reply_target(), second),
    ] {
        let (writer, _) = LinkAudioQueue::new(4, 4).unwrap().into_endpoints();
        assert!(matches!(
            AudioPeer::for_application(
                &reply,
                true,
                Arc::new(AtomicBool::new(true)),
                Input { signals },
                writer,
                4,
            ),
            Err(AdmissionError::Invalid)
        ));
    }
}

#[test]
fn application_audio_requires_qualified_key_and_preserves_listen_only_mix_minus() {
    let application = |session, transceive, sample, keyed| {
        let signals = PeerSignals::for_webrtc(uuid::Uuid::from_u128(session));
        signals.publish_pcm();
        signals.set_radio_keyed(keyed);
        signals.set_webrtc_deadline(1_000_000_000);
        let reply = signals.reply_target();
        let (writer, output) = LinkAudioQueue::new(960, 4).unwrap().into_endpoints();
        let peer = AudioPeer::for_application(
            &reply,
            transceive,
            Arc::new(AtomicBool::new(true)),
            FiniteInput {
                signals,
                samples: vec![sample; 12_800].into(),
            },
            writer,
            4,
        )
        .unwrap();
        (peer, reply, output)
    };
    let (talker, talker_reply, mut self_audio) = application(1, true, 0.125, false);
    let (listener, _, mut station_audio) = application(2, false, 0.5, true);
    let (mut graph, mut dispatcher) = LinkAudio::new(vec![talker, listener], 4).unwrap();
    let (mut node, _) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let block = |graph: &mut LinkAudio<FiniteInput>, node: &mut NodeController, born_ns| {
        graph
            .process(
                node,
                false,
                &mut [0.0; 4],
                SourcePosition {
                    born_ns,
                    ..SourcePosition::default()
                },
            )
            .unwrap();
        graph.peer_source_active()
    };

    // Receive-only input and unqualified transport PCM cannot open the station.
    assert!(!block(&mut graph, &mut node, Some(0)));
    assert!(!talker_reply.active());
    dispatcher.dispatch(1);
    let mut samples = [0.0; 4];
    assert!(station_audio.read_span(&mut samples).is_none());

    graph.peers[0].input.signals.set_radio_keyed(true);
    assert!(!block(&mut graph, &mut node, None));
    dispatcher.dispatch(1);
    assert!(block(&mut graph, &mut node, Some(0)));
    assert!(talker_reply.active());
    dispatcher.dispatch(1);
    assert!(self_audio.read_span(&mut samples).is_none());
    assert_eq!(station_audio.read_span(&mut samples).unwrap().frames, 4);
    assert_eq!(samples, [0.125; 4]);

    assert!(!block(&mut graph, &mut node, Some(999_999_000)));
    assert!(!talker_reply.active());
    talker_reply.set_rx_muted(true);
    assert!(!block(&mut graph, &mut node, Some(0)));
    assert!(!talker_reply.active());
}

#[test]
fn authoritative_asl_deadline_holds_only_after_real_audio_and_releases_at_boundary() {
    const FRAME: usize = 960;
    const BLOCK_NS: u64 = 20_000_000;
    const DEADLINE: u64 = 1_000_000_000;
    let signals = PeerSignals::new();
    signals.prepare_asl_receive_fence();
    signals.set_asl_watchdog(None);
    signals.expire_webrtc_pcm();
    signals.set_webrtc_silent_loss_deadline(DEADLINE);
    assert!(!signals.webrtc_silent_loss_allows(Some(1)));
    signals.set_asl_watchdog(Some(DEADLINE));
    let redirected = PeerSignals::redirected(&signals.reply_target());
    assert_eq!(redirected.asl_watchdog(), Some(DEADLINE));
    redirected.set_asl_watchdog(None);
    assert_eq!(signals.asl_watchdog(), None);
    redirected.set_asl_watchdog(Some(DEADLINE));
    let input = FiniteInput {
        signals,
        samples: std::collections::VecDeque::new(),
    };
    let (output, _received) = LinkAudioQueue::new(FRAME, 64).unwrap().into_endpoints();
    let source = AudioPeer::new("200", Mode::TRANSCEIVE, input, output, FRAME, 0).unwrap();
    let (mut graph, _) = LinkAudio::new(vec![source], FRAME).unwrap();
    let (mut node, _) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let tick =
        |graph: &mut LinkAudio<FiniteInput>, node: &mut NodeController, born, ptt, audible| {
            let mut rf = [0.0; FRAME];
            let result = graph
                .process(
                    node,
                    false,
                    &mut rf,
                    SourcePosition {
                        born_ns: Some(born),
                        ..SourcePosition::default()
                    },
                )
                .unwrap();
            assert_eq!(result, ptt);
            assert_eq!(rf.iter().any(|sample| sample.abs() > 0.001), audible);
        };
    tick(&mut graph, &mut node, 0, false, false);
    graph.peers[0].input.samples.extend([0.125; 14 * FRAME]);
    graph.peers[0].input.signals.publish_pcm();
    tick(&mut graph, &mut node, BLOCK_NS, true, true);
    graph.peers[0].input.samples.clear();
    tick(&mut graph, &mut node, DEADLINE - BLOCK_NS - 1, true, false);
    tick(&mut graph, &mut node, DEADLINE - BLOCK_NS, true, false);
    tick(&mut graph, &mut node, DEADLINE, false, false);

    // Renewing the hold cannot reopen a fenced or terminated peer.
    let signal = graph.peers[0].input.signals();
    signal.set_asl_watchdog(Some(DEADLINE * 2));
    signal.set_asl_receive_fenced(true);
    tick(&mut graph, &mut node, DEADLINE, false, false);
    graph.peers[0].input.signals().end();
    tick(&mut graph, &mut node, DEADLINE + BLOCK_NS, false, false);
}

#[test]
fn authoritative_asl_hard_fence_blocks_both_ptt_paths_with_buffered_pcm() {
    const FRAME: usize = 960;
    for authoritative in [true, false] {
        let signals = PeerSignals::new();
        if authoritative {
            signals.prepare_asl_receive_fence();
        }
        signals.publish_pcm();
        signals.set_radio_keyed(true);
        let input = FiniteInput {
            signals,
            samples: vec![0.125; 20 * FRAME].into(),
        };
        let (output, _received) = LinkAudioQueue::new(FRAME, 64).unwrap().into_endpoints();
        let source = AudioPeer::new("200", Mode::TRANSCEIVE, input, output, FRAME, 0).unwrap();
        let (mut graph, _) = LinkAudio::new(vec![source], FRAME).unwrap();
        let (mut node, _) = NodeController::new(
            ControllerSettings::default(),
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();
        let tick = |graph: &mut LinkAudio<FiniteInput>, node: &mut NodeController, wanted| {
            let mut rf = [0.0; FRAME];
            let ptt = graph
                .process(node, false, &mut rf, SourcePosition::default())
                .unwrap();
            assert_eq!(graph.peer_source_active(), wanted);
            assert_eq!(ptt, wanted);
            assert_eq!(rf.iter().any(|sample| sample.abs() > 0.001), wanted);
        };
        tick(&mut graph, &mut node, true);
        assert!(graph.peers[0].input.samples.len() > 10 * FRAME);
        let signal = graph.peers[0].input.signals();
        signal.set_radio_keyed(false);
        // An audio-only peer never installed the fence and keeps PCM fallback.
        signal.set_asl_receive_fenced(true);
        assert_eq!(signal.receive_epoch() & 1, u64::from(authoritative));
        if authoritative {
            let redirected = PeerSignals::redirected(&signal.reply_target());
            assert_ne!(redirected.receive_epoch() & 1, 0);
        }
        tick(&mut graph, &mut node, !authoritative);

        // An already queued legacy positive observation cannot reopen a fence.
        graph.peers[0].input.signals().set_radio_keyed(true);
        tick(&mut graph, &mut node, !authoritative);
        graph.peers[0].input.signals().end();
        tick(&mut graph, &mut node, false);
    }
}

#[test]
fn concealment_preserves_only_the_audible_prefix_at_the_existing_deadline() {
    for frames in [960, 1920, 4096] {
        let mut state = super::ReceiveState::new(48_000).unwrap();
        assert!(state.should_render(1, 12_480, false, frames));
        assert!(state.rendered(Some(frames), frames));
        let mut elapsed = 0;
        while elapsed < 2880 {
            let mut block = vec![0.125; frames];
            assert!(state.should_render(1, 0, false, frames));
            assert!(state.finish_block(Some(0), &mut block, frames));
            let allowed = frames.min(2880 - elapsed);
            assert!(block[..allowed].iter().all(|&sample| sample == 0.125));
            assert!(block[allowed..].iter().all(|&sample| sample == 0.0));
            elapsed += frames;
        }
        assert!(!state.should_render(1, 0, false, frames));
    }
    let mut state = super::ReceiveState::new(48_000).unwrap();
    assert!(state.rendered(Some(960), 960));
    assert!(state.finish_block(Some(0), &mut [0.125; 1920], 1920));
    let mut last = [0.125; 960];
    assert!(state.finish_block(Some(0), &mut last, 173));
    assert!(last[..173].iter().all(|&sample| sample == 0.125));
    assert!(last[173..].iter().all(|&sample| sample == 0.0));
    assert!(!state.finish_block(None, &mut [0.125; 960], 960));
    assert!(!state.finish_block(Some(0), &mut [0.0; 1920], 1920));
}

#[test]
fn webrtc_ptt_holds_across_one_concealed_frame() {
    const FRAME: usize = 960;
    let signals = PeerSignals::for_webrtc(uuid::Uuid::from_u128(1));
    signals.publish_pcm();
    signals.set_radio_keyed(true);
    signals.set_webrtc_deadline(1_000_000_000);
    let reply = signals.reply_target();
    let (writer, _output) = LinkAudioQueue::new(FRAME, 64).unwrap().into_endpoints();
    let talker = AudioPeer::for_application(
        &reply,
        true,
        Arc::new(AtomicBool::new(true)),
        FiniteInput {
            signals,
            samples: vec![0.125; 13 * FRAME].into(),
        },
        writer,
        FRAME,
    )
    .unwrap();
    let (mut graph, _dispatcher) = LinkAudio::new(vec![talker], FRAME).unwrap();
    let (mut node, _control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let mut born_ns = 0;
    let mut tick = |graph: &mut LinkAudio<FiniteInput>, expected_ptt, expected_sample| {
        let mut rf = [0.0; FRAME];
        let keyed = graph
            .process(
                &mut node,
                false,
                &mut rf,
                SourcePosition {
                    born_ns: Some(born_ns),
                    ..SourcePosition::default()
                },
            )
            .unwrap();
        assert_eq!(keyed, expected_ptt, "RF PTT at {born_ns} ns");
        assert_eq!(graph.peer_source_active(), expected_ptt);
        assert!(rf.iter().all(|sample| *sample == expected_sample));
        born_ns += 20_000_000;
    };

    for _ in 0..13 {
        tick(&mut graph, true, 0.125);
    }
    // The empty renderer returns Some(0) for one native block, with no new PCM epoch.
    assert!(graph.peers[0].input.samples.is_empty());
    tick(&mut graph, true, 0.0);
    let input = &mut graph.peers[0].input;
    input.samples.extend([0.25; 2 * FRAME]);
    input.signals.publish_pcm();
    tick(&mut graph, true, 0.25);
    graph.peers[0].input.signals.set_radio_keyed(false);
    tick(&mut graph, false, 0.0);
}

#[test]
fn webrtc_post_lease_callback_plays_only_already_admitted_originals() {
    struct Accepted {
        base: FiniteInput,
        originals: std::collections::VecDeque<f32>,
    }

    impl PeerInput for Accepted {
        fn source_rate(&self) -> u32 {
            self.base.source_rate()
        }

        fn signals(&self) -> &PeerSignals {
            &self.base.signals
        }

        fn available(&self) -> u64 {
            self.base.available() + self.originals.len() as u64
        }

        fn render(&mut self, output: &mut [f32]) -> Option<usize> {
            self.base.render(output)
        }

        fn render_admitted_tail(&mut self, output: &mut [f32]) -> Option<usize> {
            let count = output.len().min(self.originals.len());
            for slot in &mut output[..count] {
                *slot = self.originals.pop_front().unwrap();
            }
            output[count..].fill(0.0);
            Some(count)
        }
    }

    let signals = PeerSignals::for_webrtc(uuid::Uuid::from_u128(11));
    let reply = signals.reply_target();
    signals.set_webrtc_deadline(100_000_000);
    signals.set_webrtc_silent_loss_deadline(1_000_000_000);
    signals.set_radio_keyed(true);
    signals.publish_pcm();
    let (writer, _) = LinkAudioQueue::new(960, 4).unwrap().into_endpoints();
    let peer = AudioPeer::for_application(
        &reply,
        true,
        Arc::new(AtomicBool::new(true)),
        Accepted {
            base: FiniteInput {
                signals,
                samples: std::iter::repeat_n(0.125, 13 * 960).collect(),
            },
            // These samples are already locally accepted before lease expiry.
            originals: std::iter::repeat_n(0.375, 960).collect(),
        },
        writer,
        960,
    )
    .unwrap();
    let (mut graph, _) = LinkAudio::new(vec![peer], 960).unwrap();
    let (mut node, _) = NodeController::new(
        ControllerSettings {
            hang_ms: 0,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let mut pump = |graph: &mut LinkAudio<Accepted>, start_ns| {
        let mut out = [0.0; 960];
        let keyed = graph
            .process(
                &mut node,
                false,
                &mut out,
                SourcePosition {
                    born_ns: Some(start_ns),
                    ..SourcePosition::default()
                },
            )
            .unwrap();
        (keyed, out)
    };
    assert_eq!(pump(&mut graph, 20_000_000), (true, [0.125; 960]));
    let hard_epoch = graph.peers[0].input.signals().receive_epoch();
    graph.peers[0].input.signals().expire_webrtc_pcm();
    assert_eq!(
        graph.peers[0].input.signals().pcm_receive_epoch(),
        hard_epoch
    );
    assert_eq!(pump(&mut graph, 120_000_000), (true, [0.375; 960]));
    assert_eq!(
        pump(&mut graph, 140_000_000),
        (true, [0.0; 960]),
        "key hold cannot forward ordinary/unattested PCM or replay the tail"
    );
    graph.peers[0].input.originals.extend([0.5; 960]);
    graph.peers[0].input.signals().revoke_webrtc_receive();
    assert_eq!(pump(&mut graph, 160_000_000), (false, [0.0; 960]));
    assert_eq!(
        graph.peers[0].input.originals.len(),
        960,
        "a hard revoke cannot consume the admitted-tail adapter"
    );
}

#[test]
fn webrtc_station_holds_only_an_already_qualified_key_during_silence() {
    let signals = PeerSignals::for_webrtc(uuid::Uuid::from_u128(9));
    let reply = signals.reply_target();
    signals.set_webrtc_deadline(100_000_000);
    signals.set_webrtc_silent_loss_deadline(1_000_000_000);
    let (writer, _) = LinkAudioQueue::new(960, 4).unwrap().into_endpoints();
    let peer = AudioPeer::for_application(
        &reply,
        true,
        Arc::new(AtomicBool::new(true)),
        FiniteInput {
            signals,
            samples: std::collections::VecDeque::new(),
        },
        writer,
        960,
    )
    .unwrap();
    let (mut graph, _) = LinkAudio::new(vec![peer], 960).unwrap();
    let (mut node, _) = NodeController::new(
        ControllerSettings {
            hang_ms: 0,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let mut tick = |graph: &mut LinkAudio<FiniteInput>, start_ns| {
        let mut out = [0.0; 960];
        let keyed = graph
            .process(
                &mut node,
                false,
                &mut out,
                SourcePosition {
                    born_ns: Some(start_ns),
                    ..SourcePosition::default()
                },
            )
            .unwrap();
        (keyed, out)
    };
    graph.peers[0].input.signals.set_radio_keyed(true);
    assert_eq!(
        tick(&mut graph, 0),
        (false, [0.0; 960]),
        "a received key without admitted audio must not assert PTT"
    );

    graph.peers[0].input.samples.extend([0.125; 13 * 960]);
    graph.peers[0].input.signals.publish_pcm();
    let (keyed, out) = tick(&mut graph, 20_000_000);
    assert!(keyed, "accepted real PCM must assert station PTT");
    assert!(out.iter().all(|sample| *sample == 0.125));
    graph.peers[0].input.samples.clear();
    for frame in 2..24 {
        let (_, out) = tick(&mut graph, frame * 20_000_000);
        assert_eq!(out, [0.0; 960], "silence may not replay previous samples");
    }
    graph.peers[0].input.samples.extend([0.25; 13 * 960]);
    graph.peers[0].input.signals.publish_pcm();
    let (keyed, out) = tick(&mut graph, 480_000_000);
    assert!(keyed, "an already-qualified key holds during silent loss");
    assert!(
        out.iter().all(|sample| *sample == 0.0),
        "expired PCM leaks no audio"
    );
    graph.peers[0].input.samples.clear();

    let input = &mut graph.peers[0].input;
    input.signals.set_webrtc_deadline(620_000_000);
    input.signals.set_webrtc_silent_loss_deadline(1_520_000_000);
    input.samples.extend([0.375; 13 * 960]);
    input.signals.publish_pcm();
    let (keyed, out) = tick(&mut graph, 520_000_000);
    assert!(keyed, "fresh PCM resumes under current authority");
    assert!(out.iter().all(|sample| *sample == 0.375));
    graph.peers[0].input.samples.clear();
    assert!(
        tick(&mut graph, 980_000_000).0,
        "fresh proof renewed the hold"
    );
    assert!(
        !tick(&mut graph, 1_500_000_000).0,
        "unkey at the renewed deadline"
    );

    let input = &mut graph.peers[0].input;
    input.signals.set_webrtc_deadline(1_700_000_000);
    input.signals.set_webrtc_silent_loss_deadline(2_600_000_000);
    input.samples.extend([0.5; 13 * 960]);
    input.signals.publish_pcm();
    assert!(tick(&mut graph, 1_600_000_000).0);
    graph.peers[0].input.signals.revoke_webrtc_receive();
    let (keyed, out) = tick(&mut graph, 1_620_000_000);
    assert!(!keyed, "explicit release wins before the deadline");
    assert!(
        out.iter().all(|sample| *sample == 0.0),
        "release fences queued PCM"
    );
}

#[test]
fn webrtc_courtesy_follows_a_released_admitted_key() {
    struct ReleasingInput {
        inner: FiniteInput,
        release_on_render: bool,
    }
    impl PeerInput for ReleasingInput {
        fn source_rate(&self) -> u32 {
            self.inner.source_rate()
        }
        fn signals(&self) -> &PeerSignals {
            self.inner.signals()
        }
        fn available(&self) -> u64 {
            self.inner.available()
        }
        fn render(&mut self, output: &mut [f32]) -> Option<usize> {
            let count = self.inner.render(output);
            if std::mem::take(&mut self.release_on_render) {
                self.signals().revoke_webrtc_receive();
            }
            count
        }
    }

    let signals = PeerSignals::for_webrtc(uuid::Uuid::from_u128(1));
    let reply = signals.reply_target();
    signals.publish_pcm();
    signals.set_webrtc_deadline(1_000_000_000);
    let (writer, _reader) = LinkAudioQueue::new(960, 4).unwrap().into_endpoints();
    let peer = AudioPeer::for_application(
        &reply,
        true,
        Arc::new(AtomicBool::new(true)),
        ReleasingInput {
            inner: FiniteInput {
                signals,
                samples: vec![0.125; 12_800].into(),
            },
            release_on_render: false,
        },
        writer,
        48,
    )
    .unwrap();
    let (mut graph, mut dispatcher) = LinkAudio::new(vec![peer], 48).unwrap();
    let (mut node, _) = NodeController::new(
        ControllerSettings {
            courtesy_delay_ms: 1,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let marker =
        crate::controller::PreparedMedia::new(Some(vec![0.5; 48]), "", Default::default()).unwrap();
    node.set_webrtc_courtesy(marker);

    let mut tick = |graph: &mut LinkAudio<ReleasingInput>, node: &mut NodeController, born_ns| {
        let mut rf = [0.0; 48];
        graph
            .process(
                node,
                false,
                &mut rf,
                SourcePosition {
                    born_ns,
                    ..SourcePosition::default()
                },
            )
            .unwrap();
        dispatcher.dispatch(1);
        rf
    };

    graph.peers[0].input.signals().set_radio_keyed(true);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.125; 48]);
    assert_eq!(tick(&mut graph, &mut node, None), [0.0; 48]);
    assert_eq!(tick(&mut graph, &mut node, None), [0.0; 48]);
    graph.peers[0].input.signals().set_radio_keyed(false);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.0; 48]);
    graph.peers[0].input.signals().set_radio_keyed(true);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.125; 48]);

    graph.peers[0].input.release_on_render = true;
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.0; 48]);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.0; 48]);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.5; 48]);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.0; 48]);

    graph.peers[0]
        .input
        .signals()
        .set_webrtc_deadline(1_000_000_000);
    graph.peers[0].input.signals().set_radio_keyed(true);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.125; 48]);
    reply.set_rx_muted(true);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.0; 48]);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.0; 48]);

    reply.set_rx_muted(false);
    graph.peers[0].input.signals().set_radio_keyed(true);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.125; 48]);
    reply.close_webrtc_session();
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.0; 48]);
    assert_eq!(tick(&mut graph, &mut node, Some(0)), [0.0; 48]);
}

#[test]
fn a_private_reverse_phone_transition_invalidates_prior_audio_and_requires_another_unmute() {
    use crate::link::{PhoneAccountId, PhoneCallId, PhoneSource};
    let source = PhoneSource::new(
        PhoneAccountId::new("account").unwrap(),
        1,
        PhoneCallId::new([3; 16]).unwrap(),
        1,
        3,
    )
    .unwrap();
    let caller = PeerSignals::for_reverse_phone(source);
    let reply = caller.reply_target();
    assert!(caller.authenticate_phone());
    reply.toggle_caller_rx_mute();
    let before = reply.regeneration_origin().expect("unmuted ingress");
    caller.set_reverse_phone_attachment(false);
    assert!(reply.phone_authenticated());
    assert!(!reply.phone_media_allowed());
    assert!(!before.current());
    reply.toggle_caller_rx_mute();
    assert!(reply.rx_muted());

    caller.set_reverse_phone_attachment(true);
    assert!(reply.phone_media_allowed());
    reply.set_rx_muted(false);
    assert!(reply.rx_muted());
    reply.toggle_caller_rx_mute();
    assert!(!reply.rx_muted());
    assert!(!before.current());
}

#[test]
fn sealed_direct_peer_keys_the_final_converted_block_but_not_the_first_empty_block() {
    struct LastBlock {
        signals: PeerSignals,
        converting_tail: bool,
    }
    impl PeerInput for LastBlock {
        fn source_rate(&self) -> u32 {
            48_000
        }
        fn signals(&self) -> &PeerSignals {
            &self.signals
        }
        fn available(&self) -> u64 {
            0
        }
        fn finite_playout(&self) -> Option<bool> {
            Some(self.converting_tail)
        }
        fn render(&mut self, output: &mut [f32]) -> Option<usize> {
            assert!(self.converting_tail);
            // Converter completion is published during the block that delivers its last audio.
            self.converting_tail = false;
            output.fill(0.25);
            Some(output.len())
        }
    }

    let signals = PeerSignals::new();
    signals.publish_pcm();
    signals.set_radio_keyed(true);
    let input = LastBlock {
        signals,
        converting_tail: true,
    };
    let (outbound, _other) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let peer = AudioPeer::new("200", Mode::TRANSCEIVE, input, outbound, 960, 0).unwrap();
    let (mut graph, _) = LinkAudio::new(vec![peer], 960).unwrap();
    let (mut station, _) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let mut rf = [0.0; 960];
    assert!(
        graph
            .process(&mut station, false, &mut rf, SourcePosition::default())
            .unwrap()
    );
    assert!(rf.iter().any(|sample| sample.abs() > 0.01));
    assert!(
        !graph
            .process(&mut station, false, &mut rf, SourcePosition::default())
            .unwrap(),
        "completed finite playout must unkey on the first empty block, even before the link owner clears its previous PTT snapshot"
    );
    assert!(rf.iter().all(|sample| *sample == 0.0));
}

#[test]
fn a_rejected_crosspoint_plan_cannot_publish_stale_audio() {
    let (writer, _reader) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let input = FiniteInput {
        signals: PeerSignals::new(),
        samples: Default::default(),
    };
    let peer = AudioPeer::new("200", Mode::TRANSCEIVE, input, writer, 960, 0).unwrap();
    let (mut graph, mut dispatcher) = LinkAudio::new(vec![peer], 960).unwrap();
    let (mut node, _control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let mut offer = |graph: &mut LinkAudio<FiniteInput>| {
        graph.process(&mut node, true, &mut [0.25; 960], SourcePosition::default())
    };
    // A stale plan with fewer inputs must fail closed on either side of the queue.
    let empty = crosspoint::PeerSum::prepare(0).unwrap();
    let original = std::mem::replace(&mut graph.peer_sum, empty);
    assert_eq!(offer(&mut graph), Err(AdmissionError::Invalid));
    assert_eq!(dispatcher.dispatch(1), 0);
    graph.peer_sum = original;
    let short = crosspoint::PeerSum::prepare(1).unwrap();
    let original = std::mem::replace(&mut graph.forward_sum, short);
    for _ in 0..3 {
        assert_eq!(offer(&mut graph), Err(AdmissionError::Invalid));
        let result = dispatcher.dispatch_batch(1, |_| panic!("rejected audio"));
        assert_eq!(result.completed_blocks, 1);
    }
    graph.forward_sum = original;
    offer(&mut graph).unwrap();
    assert_eq!(dispatcher.dispatch(1), 1);
}

#[test]
fn a_receive_only_browser_cannot_prime_the_watchdog() {
    let signals = PeerSignals::for_webrtc(uuid::Uuid::from_u128(1));
    signals.publish_pcm();
    signals.set_radio_keyed(true);
    signals.set_webrtc_deadline(100_000_000);
    signals.set_webrtc_silent_loss_deadline(1_000_000_000);
    let reply = signals.reply_target();
    let (writer, _reader) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let peer = AudioPeer::for_application(
        &reply,
        false,
        Arc::new(AtomicBool::new(true)),
        FiniteInput {
            signals,
            samples: vec![0.125; 13 * 960].into(),
        },
        writer,
        960,
    )
    .unwrap();
    let (mut graph, _dispatcher) = LinkAudio::new(vec![peer], 960).unwrap();
    let (mut node, _control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    for born_ns in [0, 250_000_000] {
        let source = SourcePosition {
            born_ns: Some(born_ns),
            ..SourcePosition::default()
        };
        let mut output = [0.0; 960];
        assert!(
            !graph
                .process(&mut node, false, &mut output, source)
                .unwrap()
        );
        assert!(!graph.peer_source_active());
        assert_eq!(output, [0.0; 960]);
    }
}

#[test]
fn asl_render_cannot_renew_a_hold_across_a_closed_and_reopened_fence() {
    struct Reopened(FiniteInput);
    impl PeerInput for Reopened {
        fn source_rate(&self) -> u32 {
            self.0.source_rate()
        }
        fn signals(&self) -> &PeerSignals {
            self.0.signals()
        }
        fn available(&self) -> u64 {
            self.0.available()
        }
        fn render(&mut self, output: &mut [f32]) -> Option<usize> {
            let real = self.0.render(output);
            self.signals().set_asl_receive_fenced(true);
            self.signals().set_asl_receive_fenced(false);
            real
        }
    }

    let signals = PeerSignals::new();
    signals.prepare_asl_receive_fence();
    signals.set_asl_watchdog(Some(1_000_000_000));
    signals.publish_pcm();
    let initial = signals.receive_epoch();
    let input = Reopened(FiniteInput {
        signals,
        samples: vec![0.125; 13 * 960].into(),
    });
    let (writer, _reader) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let peer = AudioPeer::new("200", Mode::TRANSCEIVE, input, writer, 960, 0).unwrap();
    let (mut graph, _dispatcher) = LinkAudio::new(vec![peer], 960).unwrap();
    let (mut node, _control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let source = SourcePosition {
        born_ns: Some(0),
        ..SourcePosition::default()
    };
    let mut output = [0.0; 960];
    assert!(
        !graph
            .process(&mut node, false, &mut output, source)
            .unwrap()
    );
    let reopened = graph.peers[0].input.signals().receive_epoch();
    assert_ne!(reopened, initial);
    assert_eq!(reopened & 1, 0);
    assert!(graph.peers[0].asl_qualified_epoch.is_none());
    assert_eq!(output, [0.0; 960]);
}

#[test]
fn ordinary_asl_holds_only_ptt_through_loss_until_unkey_or_one_second() {
    const FRAME: usize = 960;
    const MS: u64 = 1_000_000;
    for (carrier, unkey_ms, resume) in [
        (false, 0, false),
        (true, 0, false),
        (true, 200, false),
        (false, 200, false),
        (false, 0, true),
    ] {
        let input = FiniteInput {
            signals: PeerSignals::new(),
            samples: vec![0.25; 14 * FRAME].into(),
        };
        input.signals.publish_pcm();
        input.signals.set_radio_keyed(carrier);
        input.signals.set_pcm_hold_until(1000 * MS);
        let (writer, _reader) = LinkAudioQueue::new(FRAME, 64).unwrap().into_endpoints();
        let peer = AudioPeer::new("200", Mode::TRANSCEIVE, input, writer, FRAME, 0).unwrap();
        let (mut graph, _) = LinkAudio::new(vec![peer], FRAME).unwrap();
        let (mut node, _) = NodeController::new(
            ControllerSettings::default(),
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();
        for ms in (0..=1440).step_by(20) {
            if ms == 20 {
                graph.peers[0].input.samples.clear();
            }
            if unkey_ms != 0 && ms == unkey_ms {
                graph.peers[0].input.signals.set_radio_keyed(false);
            }
            if resume && ms == 400 {
                let input = &mut graph.peers[0].input;
                input.samples.extend([0.25; FRAME]);
                input.signals.publish_pcm();
                input.signals.set_pcm_hold_until(1400 * MS);
            }
            let mut output = [0.0; FRAME];
            let ptt = graph
                .process(
                    &mut node,
                    false,
                    &mut output,
                    SourcePosition {
                        born_ns: Some(ms * MS),
                        ..SourcePosition::default()
                    },
                )
                .unwrap();
            assert_eq!(
                ptt,
                ms < if unkey_ms != 0 {
                    unkey_ms
                } else if resume {
                    1400
                } else {
                    1000
                },
                "at {ms} ms"
            );
            assert_eq!(
                output.iter().any(|&s| s != 0.0),
                ms == 0 || (resume && ms == 400)
            );
        }
    }
}

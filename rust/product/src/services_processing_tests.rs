use super::*;
use crate::configuration_radio::{PreparationError, PreparedPeer, fixture_native_peer};
use rpt_advanced_core::link::{PeerInput as Input, PeerSignals};
use std::sync::{
    Arc,
    atomic::{AtomicI16, AtomicUsize},
};

struct State {
    mode: AtomicUsize,
    rate: u32,
    processed: AtomicUsize,
    processed_samples: AtomicUsize,
    nonzero_samples: AtomicUsize,
    destroyed: AtomicUsize,
    previous: AtomicI16,
}

unsafe extern "C" fn process(
    context: *mut c_void,
    direction: u32,
    rate: u32,
    samples: *mut i16,
    count: u32,
) -> i32 {
    assert_eq!(direction, abi::URP_AST_LINK_DIRECTION_READ);
    // SAFETY: the typed graph keeps the transferred Arc and PCM block live.
    let state = unsafe { &*context.cast::<State>() };
    assert_eq!(rate, state.rate);
    state.processed.fetch_add(1, Ordering::Relaxed);
    let samples = unsafe { std::slice::from_raw_parts_mut(samples, count as usize) };
    state
        .processed_samples
        .fetch_add(samples.len(), Ordering::Relaxed);
    state.nonzero_samples.fetch_add(
        samples.iter().filter(|sample| **sample != 0).count(),
        Ordering::Relaxed,
    );
    let mode = state.mode.load(Ordering::Relaxed);
    if mode == 7 {
        samples.fill(i16::MAX);
        return -1;
    }
    for sample in samples {
        if mode == 10 {
            *sample = state.previous.swap(*sample, Ordering::Relaxed);
        } else {
            *sample /= 2;
        }
    }
    0
}

unsafe extern "C" fn process_f32(
    context: *mut c_void,
    direction: u32,
    rate: u32,
    samples: *mut f32,
    count: u32,
) -> i32 {
    assert_eq!(direction, abi::URP_AST_LINK_DIRECTION_READ);
    // SAFETY: the typed graph keeps the transferred Arc and PCM block live.
    let state = unsafe { &*context.cast::<State>() };
    assert_eq!(rate, state.rate);
    state.processed.fetch_add(1, Ordering::Relaxed);
    let samples = unsafe { std::slice::from_raw_parts_mut(samples, count as usize) };
    if state.mode.load(Ordering::Relaxed) == 7 {
        samples.fill(1.0);
        return -1;
    }
    for sample in samples {
        *sample *= 0.5;
    }
    0
}

unsafe extern "C" fn destroy(context: *mut c_void) {
    // SAFETY: the factory transferred precisely this Arc into the typed graph.
    let state = unsafe { Arc::from_raw(context.cast::<State>()) };
    state.destroyed.fetch_add(1, Ordering::Relaxed);
}

fn fixture(mode: usize) -> (Arc<State>, Result<PreparedPeer, PreparationError>) {
    fixture_with_float(mode, false, 8_000)
}

fn fixture_with_float(
    mode: usize,
    float: bool,
    rate: u32,
) -> (Arc<State>, Result<PreparedPeer, PreparationError>) {
    let state = Arc::new(State {
        mode: AtomicUsize::new(mode),
        rate,
        processed: AtomicUsize::new(0),
        processed_samples: AtomicUsize::new(0),
        nonzero_samples: AtomicUsize::new(0),
        destroyed: AtomicUsize::new(0),
        previous: AtomicI16::new(0),
    });
    // SAFETY: the factory transfers an Arc only on success, and the corresponding
    // typed callbacks process the same context and release it once on destroy.
    let graph = unsafe {
        fixture_native_peer(
            rate,
            |table| {
                table.link_process = Some(process);
                table.link_process_f32 = if float { Some(process_f32) } else { None };
                table.link_destroy = Some(destroy);
            },
            |ffmpeg, output| {
                assert!(!ffmpeg.is_null());
                match mode {
                    1 => 1,
                    2 => -1,
                    8 => 2,
                    9 => 0, // Success without a transferred handle is incompatible.
                    _ => {
                        *output = Arc::into_raw(state.clone()).cast_mut().cast();
                        0
                    }
                }
            },
        )
    };
    (state, graph)
}

struct Source {
    signals: PeerSignals,
    real: Option<usize>,
    renders: usize,
    block_sample: f32,
}
impl Source {
    fn new(real: Option<usize>) -> Self {
        Self {
            signals: PeerSignals::default(),
            real,
            renders: 0,
            block_sample: 0.5,
        }
    }
}
impl Input for Source {
    fn source_rate(&self) -> u32 {
        8000
    }
    fn source_timing_available(&self) -> bool {
        true
    }
    fn render_timed_sample(&mut self) -> Option<rpt_advanced_core::link::TimedPeerSample> {
        use rpt_advanced_core::link::{SampleProvenance, SourceCoordinate, TimedPeerSample};
        self.real?;
        self.renders += 1;
        Some(TimedPeerSample {
            sample: self.renders as f32 * 0.25,
            provenance: Some(SampleProvenance {
                position: Some(SourceCoordinate {
                    generation: 7,
                    frame: self.renders as u64,
                    fraction_billionths: 0,
                    negative: false,
                }),
                real: self.real != Some(0),
                plc: self.real == Some(0),
                ..SampleProvenance::default()
            }),
        })
    }
    fn signals(&self) -> &PeerSignals {
        &self.signals
    }
    fn available(&self) -> u64 {
        9
    }
    fn finite_playout(&self) -> Option<bool> {
        Some(true)
    }
    fn render(&mut self, samples: &mut [f32]) -> Option<usize> {
        self.renders += 1;
        samples.fill(self.block_sample);
        self.real
    }
}

#[test]
fn source_timing_survives_bypass_but_opaque_delayed_dsp_stays_unknown() {
    let mut bypass = ProcessedPeer::new(Source::new(Some(1)));
    assert!(bypass.source_timing_available());
    let first = bypass.render_timed_sample().unwrap();
    assert_eq!(first.sample, 0.25);
    assert_eq!(first.provenance.unwrap().position.unwrap().frame, 1);
    bypass.input.signals.set_dtmf_muted(true);
    let muted = bypass.render_timed_sample().unwrap();
    assert_eq!(muted.sample, 0.0);
    assert!(muted.provenance.unwrap().muted);

    let (state, processor) = fixture(10);
    let mut delayed = ProcessedPeer::modular(Source::new(Some(1)), processor.unwrap(), 4);
    assert!(!delayed.source_timing_available());
    assert_eq!(delayed.render_timed_sample().unwrap().sample, 0.0);
    let second = delayed.render_timed_sample().unwrap();
    assert_eq!(
        second.sample, 0.25,
        "DSP output belongs to the previous input"
    );
    assert_eq!(
        second.provenance, None,
        "opaque DSP cannot relabel old PCM as current source"
    );
    delayed.input.signals.set_dtmf_muted(true);
    let muted = delayed.render_timed_sample().unwrap();
    assert_eq!((muted.sample, muted.provenance), (0.0, None));
    assert_eq!(state.processed.load(Ordering::Relaxed), 3);
    drop(delayed);
    assert_eq!(state.destroyed.load(Ordering::Relaxed), 1);

    let mut failed = ProcessedPeer::new(Source::new(None));
    assert_eq!(failed.render_timed_sample(), None);
    let (state, processor) = fixture(7);
    let mut failed = ProcessedPeer::modular(Source::new(Some(1)), processor.unwrap(), 4);
    assert_eq!(failed.render_timed_sample(), None);
    assert_eq!(state.processed.load(Ordering::Relaxed), 1);
}

#[test]
fn idle_peer_graph_receives_only_silence_without_reading_or_keying_its_source() {
    for mode in [0, 7] {
        let (state, processor) = fixture(mode);
        let mut input = ProcessedPeer::modular(Source::new(Some(4)), processor.unwrap(), 4);
        let edge = input.signals().activity_edge();
        let mut scratch = [7.0; 4];
        for count in [3, 1] {
            input.silence(&mut scratch[..count]);
            assert_eq!(&scratch[..count], &[0.0; 4][..count]);
        }
        assert_eq!(input.input.renders, 0);
        assert_eq!(input.input.real, Some(4));
        assert_eq!(input.available(), 9);
        assert!(!input.signals().radio_keyed());
        assert_eq!(input.signals().activity_edge(), edge);
        assert_eq!(state.processed.load(Ordering::Relaxed), 2);
        assert_eq!(state.processed_samples.load(Ordering::Relaxed), 4);
        assert_eq!(state.nonzero_samples.load(Ordering::Relaxed), 0);
        let mut oversized = [7.0; 5];
        input.silence(&mut oversized);
        assert_eq!(oversized, [0.0; 5]);
        assert_eq!(state.processed.load(Ordering::Relaxed), 2);
    }
    let mut bypass = ProcessedPeer::new(Source::new(None));
    let mut scratch = [7.0; 4];
    bypass.silence(&mut scratch);
    assert_eq!(scratch, [0.0; 4]);
    assert_eq!(bypass.input.renders, 0);
}

#[test]
fn typed_peer_factory_rejects_errors_and_missing_owned_result() {
    for (mode, expected) in [
        (
            1,
            PreparationError::Rejected {
                status: 1,
                field: None,
            },
        ),
        (
            2,
            PreparationError::Rejected {
                status: -1,
                field: None,
            },
        ),
        (
            8,
            PreparationError::Rejected {
                status: 2,
                field: None,
            },
        ),
        (9, PreparationError::Incompatible),
    ] {
        let (state, result) = fixture(mode);
        assert_eq!(result.err(), Some(expected));
        assert_eq!(Arc::strong_count(&state), 1);
        assert_eq!(state.destroyed.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn peer_processor_filters_native_ring_output_including_concealment_once() {
    let (state, processor) = fixture(0);
    let mut input = ProcessedPeer::modular(Source::new(Some(0)), processor.unwrap(), 4);
    assert_eq!(input.source_rate(), 8000);
    assert_eq!(input.available(), 9);
    assert_eq!(input.finite_playout(), Some(true));
    assert!(!input.signals().ended());
    let mut samples = [0.0; 4];
    assert_eq!(input.render(&mut samples), Some(0));
    assert_eq!(samples, [0.25; 4]);
    assert_eq!(state.processed.load(Ordering::Relaxed), 1);
    assert_eq!(input.render_sample(), None);
    input.input.real = Some(1);
    assert_eq!(input.render_sample(), Some(0.25));
    assert_eq!(state.processed.load(Ordering::Relaxed), 2);
    drop(input);
    assert_eq!(state.destroyed.load(Ordering::Relaxed), 1);
}

#[test]
fn peer_processor_preserves_float_headroom_before_native_dsp() {
    let (state, graph) = fixture_with_float(0, true, 8_000);
    let mut source = Source::new(Some(4));
    source.block_sample = 1.25;
    let mut input = ProcessedPeer::modular(source, graph.unwrap(), 4);
    let mut samples = [0.0; 4];
    assert_eq!(input.render(&mut samples), Some(4));
    assert_eq!(samples, [0.625; 4]);
    assert_eq!(state.processed.load(Ordering::Relaxed), 1);

    let mut oversized = [0.0; 5];
    assert_eq!(input.render(&mut oversized), None);
    assert_eq!(oversized, [0.0; 5]);
    assert_eq!(state.processed.load(Ordering::Relaxed), 1);

    let (state, graph) = fixture_with_float(7, true, 8_000);
    let mut failed = ProcessedPeer::modular(Source::new(Some(4)), graph.unwrap(), 4);
    assert_eq!(failed.render(&mut samples), None);
    assert_eq!(samples, [0.0; 4]);
    assert_eq!(state.processed.load(Ordering::Relaxed), 1);
}

#[test]
fn peer_processor_failure_silences_only_its_block_and_preserves_bypass() {
    let (state, processor) = fixture(7);
    let mut input = ProcessedPeer::modular(Source::new(Some(4)), processor.unwrap(), 4);
    let mut samples = [0.0; 4];
    assert_eq!(input.render(&mut samples), None);
    assert_eq!(samples, [0.0; 4]);
    assert_eq!(state.processed.load(Ordering::Relaxed), 1);
    drop(input);
    assert_eq!(state.destroyed.load(Ordering::Relaxed), 1);
    let mut bypass = ProcessedPeer::new(Source::new(Some(4)));
    assert_eq!(bypass.render(&mut samples), Some(4));
    assert_eq!(samples, [0.5; 4]);
    let mut unavailable = ProcessedPeer::new(Source::new(None));
    assert_eq!(unavailable.render(&mut samples), None);
    assert_eq!(samples, [0.0; 4]);
    assert_eq!(unavailable.render_sample(), None);
    let mut bypass_sample = ProcessedPeer::new(Source::new(Some(1)));
    assert_eq!(bypass_sample.render_sample(), Some(0.5));
}

#[test]
fn webrtc_processed_peer_drains_admitted_originals_after_sample_expiry() {
    use crate::link::ring::{InboundPolicy, InboundRing};

    let reply = PeerSignals::for_webrtc(uuid::Uuid::from_u128(1)).reply_target();
    let (mut producer, consumer) =
        InboundRing::redirected(NATIVE_RATE, InboundPolicy::Peer, &reply).unwrap();
    let (state, graph) = fixture_with_float(0, true, NATIVE_RATE);
    let mut input = ProcessedPeer::modular(consumer, graph.unwrap(), 960).with_native_ingress();
    let observer = producer.observer();
    // A fresh talk after a hard release has a nonzero receive epoch. The
    // converter can advance even when none of its samples may be heard.
    let signals = observer.signals();
    signals.revoke_webrtc_receive();
    let epoch = signals.pcm_receive_epoch();
    for packet in 0..14 {
        assert_eq!(
            producer.write_tagged(&[0.25; 960], 19, packet * 960, &[]),
            Ok(960)
        );
    }
    signals.set_radio_keyed(true);
    signals.set_webrtc_deadline(100_000_000);
    signals.set_webrtc_silent_loss_deadline(1_000_000_000);
    let mut samples = [0.0; 960];
    input.render(&mut samples).unwrap();
    signals.expire_webrtc_pcm();

    // Drain through the wrapped peer without a new packet or a finite seal.
    let mut heard = false;
    for block in 0..5 {
        input.begin_observation_span(
            SourcePosition {
                generation: 19,
                stream: 4,
                sample: block * 960,
                born_ns: Some(100_000_000 + block * 20_000_000),
            },
            samples.len(),
        );
        let real = input.render_admitted_tail(&mut samples).unwrap();
        heard |= real > 0 && samples.iter().any(|s| (s - 0.125).abs() < 0.01);
    }
    assert!(
        heard,
        "the admitted tail must pass through the half-gain DSP"
    );
    assert_eq!(input.finite_playout(), None);
    assert_eq!(signals.pcm_receive_epoch(), epoch);
    let meters = observer.native_ingress().unwrap();
    for stage in [meters.ring_output, meters.dsp_output] {
        assert!(stage.measurement.unwrap().valid_samples > 0);
    }

    signals.set_dtmf_muted(true);
    assert_eq!(input.render_admitted_tail(&mut samples), Some(0));
    assert!(input.native_real_count(0) > 0);
    assert_eq!(samples, [0.0; 960]);
    assert_eq!(state.processed.load(Ordering::Relaxed), 7);
}

#[test]
fn failed_native_peer_dsp_clears_its_meter_without_erasing_the_ring_meter() {
    use crate::{link::ring::tests::receive_render_endpoints, status_meter::Quality};

    let (state, graph) = fixture_with_float(0, true, NATIVE_RATE);
    let (mut producer, consumer, mark_unavailable) = receive_render_endpoints();
    let observer = producer.observer();
    let mut input = ProcessedPeer::modular(consumer, graph.unwrap(), 960).with_native_ingress();
    assert_eq!(producer.write(&[0.25; 1_280]), Ok(1_280));
    producer.finish().unwrap();

    let mut render = |block: u64, audio: &mut [f32]| {
        input.begin_observation_span(
            SourcePosition {
                generation: 19,
                stream: 4,
                sample: block * 960,
                born_ns: Some(block * 20_000_000),
            },
            audio.len(),
        );
        input.render(audio)
    };
    let mut samples = [0.0; 960];
    for block in 0..5 {
        assert!(render(block, &mut samples).is_some());
    }
    let before = observer.native_ingress().unwrap();
    assert!(before.dsp_output.measurement.unwrap().valid_samples > 0);

    state.mode.store(7, Ordering::Relaxed);
    assert_eq!(render(5, &mut samples), None);
    assert_eq!(samples, [0.0; 960]);
    let after = observer.native_ingress().unwrap();
    assert!(after.ring_output.measurement.unwrap().valid_samples > 0);
    let dsp = after.dsp_output.measurement.unwrap();
    assert_eq!(dsp.quality, Quality::Fault);
    assert_eq!(dsp.valid_samples, 0);

    state.mode.store(0, Ordering::Relaxed);
    assert!(render(6, &mut samples).is_some());
    mark_unavailable();
    assert_eq!(render(7, &mut samples), None);
    assert_eq!(samples, [0.0; 960]);
    let lost = observer.native_ingress().unwrap();
    for stage in [lost.ring_output, lost.dsp_output] {
        let measurement = stage.measurement.unwrap();
        assert_eq!(measurement.quality, Quality::Unavailable);
        assert_eq!(measurement.valid_samples, 0);
    }
}

#[test]
fn peer_processor_rejects_oversized_blocks_and_failed_single_samples() {
    for mode in [0, 7] {
        let (state, processor) = fixture(mode);
        let mut input = ProcessedPeer::modular(Source::new(Some(1)), processor.unwrap(), 4);
        let mut oversized = [1.0; 5];
        assert_eq!(input.render(&mut oversized), None);
        assert_eq!(oversized, [0.0; 5]);
        assert_eq!(state.processed.load(Ordering::Relaxed), 0);
        if mode == 7 {
            assert_eq!(input.render_sample(), None);
            assert_eq!(state.processed.load(Ordering::Relaxed), 1);
        }
        drop(input);
        assert_eq!(state.destroyed.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn peer_processor_mutes_final_output_using_current_dtmf_state() {
    let (state, processor) = fixture(0);
    let mut input = ProcessedPeer::modular(Source::new(Some(1)), processor.unwrap(), 4);
    for muted in [true, false] {
        // Ring output can precede a detector-state change, and stateful DSP can
        // retain tone history. Qualification must therefore gate the final PCM.
        input.signals().set_dtmf_muted(muted);
        let mut samples = [0.0; 4];
        assert_eq!(input.render(&mut samples), Some(1));
        let expected = if muted { 0.0 } else { 0.25 };
        assert_eq!(samples, [expected; 4]);
        assert_eq!(input.render_sample(), Some(expected));
    }
    assert_eq!(state.processed.load(Ordering::Relaxed), 4);
}

#[test]
fn typed_station_preparation_selects_the_peer_graph_for_the_actual_port() {
    use crate::{configuration_radio::RadioPreparationApi, fixture::station};
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use serde_json::json;

    let prepared = station::prepare(
        &[
            (station::LOCAL, "selected", json!({})),
            (station::SECOND_LOCAL, "other", json!({})),
        ],
        &[(
            station::LOCAL,
            ResourceKind::PeerAudio,
            "",
            json!({"input_gain_db":-6}),
        )],
    );
    let api = RadioPreparationApi::open().unwrap();
    let ports = &prepared.runtime().radio;
    let selected = api
        .prepare_link(
            ports
                .port(station::LOCAL.parse().unwrap())
                .unwrap()
                .processing
                .link
                .as_ref(),
        )
        .unwrap();
    let neutral = api
        .prepare_link(
            ports
                .port(station::SECOND_LOCAL.parse().unwrap())
                .unwrap()
                .processing
                .link
                .as_ref(),
        )
        .unwrap();
    assert!(!selected.equivalent(&neutral).unwrap());
    let graph = selected.prepare_peer(8000, 160).unwrap();
    let bypass = neutral.prepare_peer(8000, 160).unwrap();
    drop((api, prepared, selected, neutral));

    let mut selected = ProcessedPeer::modular(Source::new(Some(160)), graph, 160);
    let mut neutral = ProcessedPeer::modular(Source::new(Some(160)), bypass, 160);
    let mut wet = [0.0; 160];
    let mut dry = [0.0; 160];
    assert_eq!(selected.render(&mut wet), Some(160));
    assert_eq!(neutral.render(&mut dry), Some(160));
    assert_eq!(dry, [0.5; 160]);
    assert!(wet[120] > 0.0 && wet[120] < dry[120]);
}

#[test]
fn native_link_observer_outlives_its_matching_rate_graph_and_exposes_no_mismatched_values() {
    use crate::configuration_radio::{ProviderOutputState, RadioPreparationApi};

    let role = RadioPreparationApi::open()
        .unwrap()
        .prepare_link(None)
        .unwrap();
    let mismatch = role.prepare_peer(8_000, 960).unwrap().output_observer();
    assert!(matches!(
        mismatch.output().state,
        ProviderOutputState::RateMismatch
    ));

    let mut graph = role.prepare_peer(48_000, 960).unwrap();
    let observer = graph.output_observer();
    for _ in 0..60 {
        let mut pcm: [i16; 960] = std::array::from_fn(|i| {
            (3650.0 * (std::f64::consts::TAU * (i % 48) as f64 / 48.0).sin()) as i16
        });
        graph.process(&mut pcm).unwrap();
    }
    let ProviderOutputState::Observed(first) = observer.output().state else {
        panic!("expected the native 48 kHz output observer");
    };
    assert_ne!(first.loudness_epoch, 0);
    assert!(first.valid_samples >= 19_200);
    assert!(first.processed_blocks > 0);
    assert!(first.integrated_lufs.is_some() && first.true_peak_dbtp.is_some());
    drop(graph);
    let ProviderOutputState::Observed(retained) = observer.output().state else {
        panic!("the released observer must survive graph destruction");
    };
    assert_eq!(retained, first);
}

#[test]
fn unavailable_link_observations_preserve_native_peer_audio() {
    use crate::configuration_radio::{ProviderOutputState, RadioPreparationApi};

    enum Failure {
        Missing,
        Create,
        Read,
    }

    unsafe extern "C" fn decline_create(_: *mut c_void, out: *mut *mut c_void) -> i32 {
        // SAFETY: link_observer_create receives one writable output slot.
        unsafe { out.write(ptr::null_mut()) };
        -1
    }
    unsafe extern "C" fn decline_read(
        _: *const c_void,
        _: *mut crate::abi::UrpAstLinkObservation,
    ) -> i32 {
        -1
    }

    for failure in [Failure::Missing, Failure::Create, Failure::Read] {
        // SAFETY: only the optional observation callbacks change. Neither failing
        // callback transfers a lease; a successful create retains its native destroy.
        let api = unsafe {
            RadioPreparationApi::fixture_descriptors(|ordinary, _| match failure {
                Failure::Missing => ordinary.link_observer_create = None,
                Failure::Create => ordinary.link_observer_create = Some(decline_create),
                Failure::Read => ordinary.link_observer_read = Some(decline_read),
            })
        }
        .unwrap();
        let mut graph = api
            .prepare_link(None)
            .unwrap()
            .prepare_peer(48_000, 960)
            .unwrap();
        let observer = graph.output_observer();
        let mut pcm: [i16; 960] = std::array::from_fn(|i| if i % 48 < 24 { 2048 } else { -2048 });
        graph.process(&mut pcm).unwrap();
        assert!(pcm.iter().any(|&sample| sample > 0));
        assert!(pcm.iter().any(|&sample| sample < 0));
        let output = observer.output();
        assert_eq!(output.rate, 48_000);
        assert!(matches!(
            (failure, output.state),
            (
                Failure::Missing | Failure::Create,
                ProviderOutputState::ObserverUnavailable
            ) | (Failure::Read, ProviderOutputState::ReadFailed)
        ));
    }
}

#[test]
fn peer_dsp_handles_the_controller_frame_limit_before_dispatching_to_a_provider() {
    let maximum = crate::host::MAXIMUM_FRAMES;
    for float in [false, true] {
        let (provider, graph) = fixture_with_float(0, float, 48_000);
        let mut peer = ProcessedPeer::modular(Source::new(Some(maximum)), graph.unwrap(), maximum);
        let mut pcm = vec![0.0; maximum + 1];

        assert_eq!(peer.render(&mut pcm[..maximum]), Some(maximum));
        assert!(pcm[..maximum].iter().all(|&sample| sample == 0.25));
        assert_eq!(provider.processed.load(Ordering::Relaxed), 1);

        assert_eq!(peer.render(&mut pcm), None);
        assert!(pcm.iter().all(|&sample| sample == 0.0));
        assert_eq!(provider.processed.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn peer_dsp_protects_signed_input_and_float_output_at_their_own_boundaries() {
    for float in [false, true] {
        let (_, graph) = fixture_with_float(0, float, 8_000);
        let mut peer = ProcessedPeer::modular(Source::new(Some(4)), graph.unwrap(), 4);
        // The fixture graph halves its input. The float graph can consume the
        // original headroom, while the signed graph must first preserve shape.
        let mut pcm = [-3.0, -2.0, 1.0, 3.0];
        assert!(peer.process(&mut pcm));
        let level = if float { 0.9 } else { 0.45 };
        for (actual, ratio) in pcm.iter().zip([-1.0, -2.0 / 3.0, 1.0 / 3.0, 1.0]) {
            assert!((actual - ratio * level).abs() <= 1.0 / 32768.0);
        }
    }
    // A fresh signed graph must distinguish the legal asymmetric extrema.
    let (_, graph) = fixture(0);
    let mut peer = ProcessedPeer::modular(Source::new(Some(2)), graph.unwrap(), 2);
    let mut extrema = [-1.0, 1.0];
    assert!(peer.process(&mut extrema));
    assert_eq!(extrema, [-0.5, 16383.0 / 32768.0]);
}

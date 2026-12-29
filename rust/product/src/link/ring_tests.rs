use super::*;
use std::sync::OnceLock;

type PushCallback = unsafe extern "C" fn(*mut ffi::rpcr3_ring, *const f32, u64, *mut u64) -> i32;
static PUSH_CALLBACK: OnceLock<PushCallback> = OnceLock::new();
type MuteCallback =
    unsafe extern "C" fn(*mut ffi::rpcr3_ring, u64, *const MuteSpan, u32, *mut u32) -> i32;
static MUTE_CALLBACK: OnceLock<MuteCallback> = OnceLock::new();
thread_local! {
    static TIMED_RESULT_MODE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static PUSH_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PUSH_SCRIPT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PUSH_CANCEL: std::cell::Cell<Option<(*const std::sync::atomic::AtomicU64, u64, usize)>> = const { std::cell::Cell::new(None) };
    static GAP_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

unsafe extern "C" fn malformed_timed_sample(
    _: *mut ffi::rpcr3_ring,
    sample: *mut f32,
    timing: *mut ffi::rpcr3_timed_sample_v1,
) -> i32 {
    // SAFETY: the consumer supplies complete writable stack records.
    let (sample, timing) = unsafe { (&mut *sample, &mut *timing) };
    *sample = 0.75 / RING_HEADROOM;
    match TIMED_RESULT_MODE.get() {
        0 => return -3,
        1 => timing.struct_size = 8,
        2 => timing.reserved = 1,
        _ => timing.source_fraction_billionths = 1_000_000_000,
    }
    0
}

#[test]
fn timed_consumer_rejects_failed_or_malformed_provider_results() {
    for mode in 0..4 {
        TIMED_RESULT_MODE.set(mode);
        // SAFETY: the copied table and original callbacks remain live until
        // both endpoints drop at this iteration's end; no foreign state is used.
        let (mut producer, mut consumer) = unsafe {
            let mut api = *ffi::rpcr3_descriptor();
            api.ring_consumer_render_sample_timed = Some(malformed_timed_sample);
            InboundRing::from_descriptor(8000, InboundPolicy::Phone, Box::leak(Box::new(api)))
        }
        .unwrap();
        assert_eq!(producer.write(&[0.25; 160]), Ok(160));
        assert_eq!(consumer.render_timed_sample(), Err(RingError));
        assert_eq!(consumer.observe().unwrap().available_samples, 160);
    }
}

#[test]
fn tone_origin_waits_for_control_to_reclaim_the_finished_source() {
    let first = PeerSignals::new();
    let second = PeerSignals::new();
    let (mut publish, next) = rtrb::RingBuffer::new(3);
    let (retired, mut reclaim) = rtrb::RingBuffer::new(1);
    let mut markers = MarkerReader {
        next,
        retired,
        current: None,
    };
    for (start, origin) in [
        (5, None),
        (10, first.reply_target().regeneration_origin()),
        (20, second.reply_target().regeneration_origin()),
    ] {
        assert!(publish.push(OriginMarker { start, origin }).is_ok());
    }
    assert!(!markers.permits(4));
    assert!(markers.permits(5));
    assert!(markers.permits(10));
    assert!(!markers.permits(20));
    assert_eq!(
        markers.current.as_ref().map(|marker| marker.start),
        Some(10)
    );

    assert_eq!(reclaim.pop().unwrap().start, 5);
    assert!(markers.permits(20));
    assert_eq!(reclaim.pop().unwrap().start, 10);
    second.end();
    assert!(!markers.permits(21));
}

#[test]
fn regenerated_digit_waits_for_the_playout_marker_to_drain() {
    use crate::link::regeneration::RegenerationProducer;
    use rpt_advanced_core::{audio::DtmfGenerator, config::ResolvedDtmfRegenerationSettings};
    use std::time::{Duration, Instant};

    let (mut writer, mut reader) = InboundRing::regeneration().unwrap();
    // Model a full marker lane without needing a long backlog of radio commands.
    let (publish, receive) = rtrb::RingBuffer::new(1);
    writer.next = publish;
    reader.1.as_mut().unwrap().next = receive;
    let delay = writer.output_delay_samples().unwrap() as usize;
    let (mut digits, pending) = rtrb::RingBuffer::new(2);
    let mut regeneration = RegenerationProducer::new(
        ResolvedDtmfRegenerationSettings {
            enabled: true,
            duration_ms: 60,
            gap_ms: 20,
            level_dbfs: -12,
        },
        pending,
        writer,
        960,
    )
    .unwrap();
    digits.push('5'.into()).unwrap();
    digits.push('6'.into()).unwrap();

    let now = Instant::now();
    let due = now + Duration::from_millis(500);
    regeneration.pump(now).unwrap();
    for _ in 0..5 {
        regeneration.pump(due).unwrap();
    }
    assert_eq!(reader.available(), 3840);
    assert_eq!(digits.slots(), 1);
    regeneration.pump(due).unwrap();
    assert_eq!(reader.available(), 3840);
    assert_eq!(
        digits.slots(),
        1,
        "marker backpressure consumed the second digit"
    );

    let mut actual: Vec<_> = (0..960)
        .filter_map(|_| reader.render_sample().unwrap())
        .collect();
    assert!(actual.iter().any(|sample| sample.abs() > 0.05));
    regeneration.pump(due).unwrap();
    assert_eq!(digits.slots(), 2);
    for _ in 0..12 {
        regeneration.pump(due).unwrap();
        actual.extend((0..960).filter_map(|_| reader.render_sample().unwrap()));
    }
    let mut expected = vec![0.0; delay];
    for digit in ['5', '6'] {
        let mut pcm = [0.0; 3840];
        assert_eq!(
            DtmfGenerator::new(digit, 60, 20, -12)
                .unwrap()
                .render(&mut pcm)
                .unwrap(),
            pcm.len()
        );
        expected.extend(pcm);
    }
    assert_eq!(actual.len(), expected.len());
    assert_eq!(
        actual
            .iter()
            .zip(&expected)
            .position(|(received, expected)| received != expected),
        None,
        "the drained samples must preserve both digits and their gaps"
    );
}

#[test]
fn tagged_source_muting_follows_finite_resets_without_becoming_loss_or_plc() {
    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
    for (start, interval_only, current_mute, expected_audible) in [
        (1000, false, false, false),
        (1640, true, false, false),
        (2280, false, false, true),
        (2920, false, true, false),
        (3560, false, false, true),
    ] {
        let spans = [MuteSpan {
            start,
            end: start + 640,
        }];
        let tagged = if interval_only || start >= 2280 {
            &[][..]
        } else {
            &spans[..]
        };
        assert_eq!(
            producer.write_tagged(&[0.5; 640], 7, start, tagged),
            Ok(640)
        );
        if interval_only {
            assert_eq!(producer.mute(7, &spans), Ok(1));
        }
        producer.signals().set_dtmf_muted(current_mute);
        let token = producer.finish().unwrap();
        let mut real = 0;
        let mut audible = false;
        for _ in 0..10 {
            let mut output = [0.0; 960];
            real += consumer.render(&mut output).unwrap();
            audible |= output.iter().any(|sample| sample.abs() > 0.1);
            if producer.finish_status(token) == Ok(FinishState::Drained) {
                break;
            }
        }
        assert_eq!(producer.finish_status(token), Ok(FinishState::Drained));
        assert!(real != 0);
        assert_eq!(audible, expected_audible, "source start {start}");
        assert_eq!(producer.observer().observe().unwrap().missing_samples, 0);
    }
}

#[test]
fn finite_echo_peer_drains_a_subtarget_burst_without_changing_ordinary_peer_policy() {
    use rpt_advanced_core::{
        audio::LinkAudioQueue,
        controller::{ControllerSettings, CourtesySettings, NodeController},
        link::{AudioPeer, LinkAudio, Mode},
    };
    let (mut producer, consumer) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
    assert_eq!(producer.write(&[0.25; 640]), Ok(640));
    let token = producer.finish().unwrap();
    assert_eq!(producer.finish_status(token), Ok(FinishState::Pending));
    assert_eq!(producer.write(&[0.5]), Ok(0));
    let (outbound, _) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let peer = AudioPeer::new("200", Mode::TRANSCEIVE, consumer, outbound, 960, 0).unwrap();
    let (mut links, _) = LinkAudio::new(vec![peer], 960).unwrap();
    let (mut controller, _control) = NodeController::new(
        ControllerSettings {
            hang_ms: 0,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    // Codec PLC lookahead may produce no real PCM in a tiny callback, but the
    // retained finite tail still owns receive activity until it actually drains.
    links
        .process(
            &mut controller,
            false,
            &mut [0.0; 1],
            rpt_advanced_core::link::SourcePosition::default(),
        )
        .unwrap();
    assert_eq!(links.active_count(), 1);
    assert_eq!(producer.finish_status(token), Ok(FinishState::Pending));
    let mut heard = false;
    let mut output = [0.0; 960];
    for _ in 0..10 {
        output.fill(0.0);
        links
            .process(
                &mut controller,
                false,
                &mut output,
                rpt_advanced_core::link::SourcePosition::default(),
            )
            .unwrap();
        heard |= output.iter().any(|sample| sample.abs() > 0.1);
        if producer.finish_status(token) == Ok(FinishState::Drained) {
            break;
        }
    }
    assert!(
        heard,
        "a finite Echo burst must bypass the ordinary 260ms startup gate"
    );
    assert_eq!(producer.finish_status(token), Ok(FinishState::Drained));
    output.fill(0.0);
    links
        .process(
            &mut controller,
            false,
            &mut output,
            rpt_advanced_core::link::SourcePosition::default(),
        )
        .unwrap();
    assert_eq!(links.active_count(), 0);
    assert_eq!(producer.observer().observe().unwrap().missing_samples, 0);
}

#[test]
fn ordinary_ring_accepts_pre_finite_prefix_but_echo_rejects_it_before_creation() {
    unsafe {
        let original = *ffi::rpcr3_descriptor();
        let size = std::mem::offset_of!(ffi::rpcr3_descriptor, ring_producer_finish);
        let mut prefix = vec![0_usize; size / size_of::<usize>()];
        ptr::copy_nonoverlapping(
            (&original as *const ffi::rpcr3_descriptor).cast::<u8>(),
            prefix.as_mut_ptr().cast::<u8>(),
            size,
        );
        let pointer = prefix.as_mut_ptr().cast::<ffi::rpcr3_descriptor>();
        ptr::addr_of_mut!((*pointer).struct_size).write(size as u32);
        let (mut producer, _) =
            InboundRing::from_descriptor(8000, InboundPolicy::Peer, pointer).unwrap();
        assert_eq!(producer.finish_status(1), Err(RingError));
        assert_eq!(producer.write_tagged(&[0.25], 1, 0, &[]), Ok(1));
        assert!(InboundRing::from_descriptor(8000, InboundPolicy::Echo, pointer).is_err());
    }
}

#[test]
fn finite_prefix_remains_readable_without_the_optional_timed_tail() {
    // SAFETY: copied process-lifetime descriptor functions retain their original
    // ABI. Only the readable prefix declaration is reduced for each case.
    unsafe {
        let original = *ffi::rpcr3_descriptor();
        let timed = std::mem::offset_of!(ffi::rpcr3_descriptor, ring_consumer_render_sample_timed);
        for size in [timed, timed + size_of::<usize>() - 1] {
            let mut api = original;
            api.struct_size = size as u32;
            let pointer = Box::leak(Box::new(api));
            let checked = checked_descriptor(pointer).unwrap();
            assert!(
                checked.ring_producer_finish.is_some(),
                "complete finite prefix was discarded"
            );
            assert!(checked.ring_finish_status.is_some());
            assert!(checked.ring_consumer_render_sample_timed.is_none());
            assert!(InboundRing::from_descriptor(8000, InboundPolicy::Echo, pointer).is_ok());
        }
    }
}

#[test]
fn receiver_and_regeneration_require_tagged_and_timed_ring_operations() {
    for missing_tagged in [false, true] {
        // SAFETY: all supplied callbacks remain the released implementation.
        // The descriptor stays live until the generic media endpoints are dropped.
        unsafe {
            let mut api = *ffi::rpcr3_descriptor();
            if missing_tagged {
                api.ring_producer_push_tagged = None;
            } else {
                api.ring_consumer_render_sample_timed = None;
            }
            assert!(
                InboundRing::receiver_from_descriptor(
                    48000,
                    InboundPolicy::Peer,
                    &api,
                    PeerSignals::new()
                )
                .is_err()
            );
            assert!(InboundRing::from_descriptor(48000, InboundPolicy::Media, &api).is_ok());
            assert!(InboundRing::regeneration_from_descriptor(&api).is_err());
        }
    }
}

#[test]
fn ordinary_untagged_peer_remains_silent_after_receive_epoch_changes() {
    use rpt_advanced_core::link::MediaIsolation;

    // SAFETY: retain the real callbacks and keep the copied descriptor live for both endpoints.
    let mut api = unsafe { *ffi::rpcr3_descriptor() };
    api.ring_producer_push_tagged = None;
    api.ring_consumer_render_sample_timed = None;
    // SAFETY: the ordinary ring supports a provider without these optional operations.
    let (mut producer, mut consumer) =
        unsafe { InboundRing::from_descriptor(8000, InboundPolicy::Peer, &api) }.unwrap();
    let isolation = Arc::new(MediaIsolation::default());
    producer
        .signals()
        .reply_target()
        .bind_media_isolation(Arc::clone(&isolation));

    let mut output = [0.0; 960];
    assert_eq!(producer.write(&[0.25; 4096]), Ok(4096));
    assert!(consumer.render(&mut output).unwrap() > 0);
    assert!(output.iter().any(|sample| sample.abs() > 0.1));

    drop(isolation.hold().unwrap());
    assert_ne!(producer.epoch(), 0);
    assert_eq!(producer.write(&[0.25; 160]), Ok(160));
    assert_eq!(consumer.render(&mut output), Ok(0));
    assert_eq!(output, [0.0; 960]);
    assert!(!consumer.fresh());
}

#[test]
fn local_scalar_playout_excludes_samples_accepted_before_carrier_opened() {
    let policy = InboundPolicy::Local {
        squelch_delay_ms: 0,
    };
    let (mut producer, mut consumer) = InboundRing::open_receiver(48000, policy).unwrap();
    producer.local_epoch(1);
    consumer.local_epoch(1);
    assert_eq!(producer.write(&[0.25; 960]), Ok(960));
    assert_eq!(consumer.render_sample(), Ok(None));

    producer.local_epoch(2);
    consumer.local_epoch(2);
    for _ in 0..960 {
        assert_eq!(consumer.render_sample(), Ok(None));
    }
    assert_eq!(producer.write(&[-0.25; 960]), Ok(960));
    assert!((0..1920).any(|_| {
        consumer
            .render_sample()
            .unwrap()
            .is_some_and(|sample| sample < -0.1)
    }));
    assert!(consumer.fresh());
}

#[test]
fn isolation_during_native_render_discards_the_entire_peer_block() {
    use rpt_advanced_core::link::MediaIsolation;
    use std::{
        cell::Cell,
        sync::mpsc::{Receiver, SyncSender, sync_channel},
        thread,
        time::Duration,
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Delivery {
        FirstBlock,
        StableBlock,
        SingleSample,
    }

    struct RenderCut {
        remaining: usize,
        delivery: Delivery,
        observed_audio: bool,
        ready: SyncSender<()>,
        isolated: Receiver<()>,
    }
    thread_local! {
        static CUT: Cell<Option<RenderCut>> = const { Cell::new(None) };
    }

    fn at_boundary(code: i32, delivery: Delivery, real: bool) -> i32 {
        if code != 0 {
            return code;
        }
        if let Some(mut cut) = CUT.take() {
            if cut.delivery != delivery {
                return -1;
            }
            cut.observed_audio |= real;
            cut.remaining -= 1;
            if cut.remaining != 0 {
                CUT.set(Some(cut));
            } else if !cut.observed_audio
                || cut.ready.send(()).is_err()
                || cut.isolated.recv_timeout(Duration::from_secs(3)).is_err()
            {
                return -1;
            }
        }
        0
    }

    unsafe extern "C" fn timed(
        ring: *mut ffi::rpcr3_ring,
        sample: *mut f32,
        timing: *mut ffi::rpcr3_timed_sample_v1,
    ) -> i32 {
        // SAFETY: forward the live native ring and the original writable outputs.
        let code = unsafe {
            ((*ffi::rpcr3_descriptor())
                .ring_consumer_render_sample_timed
                .unwrap())(ring, sample, timing)
        };
        at_boundary(
            code,
            Delivery::FirstBlock,
            code == 0 && unsafe { (*sample).abs() > 0.001 },
        )
    }

    unsafe extern "C" fn bulk(
        ring: *mut ffi::rpcr3_ring,
        samples: *mut f32,
        frames: u64,
        real: *mut u64,
    ) -> i32 {
        // SAFETY: the unique ring consumer lends writable output storage to the real provider.
        let code = unsafe {
            ((*ffi::rpcr3_descriptor()).ring_consumer_render.unwrap())(ring, samples, frames, real)
        };
        at_boundary(
            code,
            Delivery::StableBlock,
            code == 0 && unsafe { *real != 0 },
        )
    }

    unsafe extern "C" fn scalar(
        ring: *mut ffi::rpcr3_ring,
        sample: *mut f32,
        real: *mut bool,
    ) -> i32 {
        // SAFETY: the unique consumer forwards its original writable sample and flag.
        let code = unsafe {
            ((*ffi::rpcr3_descriptor())
                .ring_consumer_render_sample
                .unwrap())(ring, sample, real)
        };
        at_boundary(code, Delivery::SingleSample, code == 0 && unsafe { *real })
    }

    // SAFETY: retain the released descriptor and every unmodified callback until both drops.
    let mut api = unsafe { *ffi::rpcr3_descriptor() };
    api.ring_consumer_render_sample_timed = Some(timed);
    api.ring_consumer_render = Some(bulk);
    api.ring_consumer_render_sample = Some(scalar);
    for delivery in [
        Delivery::FirstBlock,
        Delivery::StableBlock,
        Delivery::SingleSample,
    ] {
        let first_block = delivery == Delivery::FirstBlock;
        let (mut producer, mut consumer) =
            unsafe { InboundRing::from_descriptor(8000, InboundPolicy::Peer, &api) }.unwrap();
        let isolation = Arc::new(MediaIsolation::default());
        producer
            .signals()
            .reply_target()
            .bind_media_isolation(Arc::clone(&isolation));
        // A completed programme cut starts a fresh, admitted media epoch.
        drop(isolation.hold().unwrap());
        assert_eq!(producer.write_tagged(&[0.25; 2048], 7, 0, &[]), Ok(2048));
        let mut pcm = [0.0; 960];
        if !first_block {
            assert!(consumer.render(&mut pcm).unwrap() > 0);
        }
        assert_eq!(consumer.fresh(), !first_block);

        let (ready, native_rendered) = sync_channel(1);
        let (isolated, admitted_cut) = sync_channel(1);
        let (release, rendered) = sync_channel(1);
        thread::scope(|scope| {
            let control_isolation = Arc::clone(&isolation);
            let control = scope.spawn(move || {
                native_rendered
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
                let _claim = control_isolation.hold().unwrap();
                isolated.send(()).unwrap();
                rendered.recv_timeout(Duration::from_secs(3)).unwrap();
            });
            // In the timed path, keep rendering real audio until the last sample of this block.
            CUT.set(Some(RenderCut {
                remaining: if first_block { pcm.len() } else { 1 },
                delivery,
                observed_audio: false,
                ready,
                isolated: admitted_cut,
            }));
            let result = match delivery {
                Delivery::SingleSample => {
                    pcm.fill(0.0);
                    consumer
                        .render_sample()
                        .map(|sample| usize::from(sample.is_some()))
                }
                _ => consumer.render(&mut pcm),
            };
            let cut_was_applied = CUT.take().is_none() && isolation.epoch() & 1 != 0;
            release.send(()).unwrap();
            control.join().unwrap();
            assert!(cut_was_applied);
            assert_eq!(result, Ok(0));
            assert_eq!(pcm, [0.0; 960]);
        });
    }
}

thread_local! {
    static BEFORE_TIMED_EPOCH_RECHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn before_timed_receive_epoch_recheck() {
    if let Some(callback) = BEFORE_TIMED_EPOCH_RECHECK.take() {
        callback();
    }
}

#[test]
fn timed_peer_sample_is_discarded_when_isolation_changes_after_freshness_check() {
    use rpt_advanced_core::link::MediaIsolation;
    use std::{sync::mpsc::sync_channel, time::Duration};

    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
    let isolation = Arc::new(MediaIsolation::default());
    producer
        .signals()
        .reply_target()
        .bind_media_isolation(Arc::clone(&isolation));
    drop(isolation.hold().unwrap());
    let original_epoch = producer.epoch();
    assert_ne!(original_epoch, 0);
    for packet in 0..12 {
        assert_eq!(
            producer.write_tagged(&[0.25; 160], 7, packet * 160, &[]),
            Ok(160)
        );
    }
    assert!((0..12_000).any(|_| {
        let sample = consumer.render_timed_sample().unwrap();
        consumer.fresh() && sample.sample > 0.1
    }));

    let (rendered, ready) = sync_channel(1);
    let (released, revoked) = sync_channel(1);
    let station = std::thread::spawn(move || {
        ready.recv_timeout(Duration::from_secs(3)).unwrap();
        drop(isolation.hold().unwrap());
        released.send(()).unwrap();
    });
    BEFORE_TIMED_EPOCH_RECHECK.set(Some(Box::new(move || {
        rendered.send(()).unwrap();
        revoked.recv_timeout(Duration::from_secs(3)).unwrap();
    })));
    let stale = consumer.render_timed_sample().unwrap();
    station.join().unwrap();
    assert!(BEFORE_TIMED_EPOCH_RECHECK.take().is_none());
    assert_ne!(producer.epoch(), original_epoch);
    assert_eq!(stale.sample, 0.0);
    let timing = stale.provenance.unwrap();
    assert!(timing.muted && !timing.real);
    assert!(!consumer.fresh());

    let mut source_frame = 12 * 160;
    assert!((0..24).any(|_| {
        let accepted = producer
            .write_tagged(&[-0.25; 160], 7, source_frame, &[])
            .unwrap();
        source_frame += accepted as u64;
        (0..960).any(|_| {
            let sample = consumer.render_timed_sample().unwrap();
            consumer.fresh() && sample.sample < -0.1
        })
    }));
}

#[test]
fn untimed_local_ring_stays_muted_on_carrier_transition() {
    // SAFETY: the released descriptor is process-lifetime immutable.
    let mut api = unsafe { *ffi::rpcr3_descriptor() };
    api.ring_consumer_render_sample_timed = None;
    // SAFETY: the copied descriptor keeps its real callback lifetimes and outlives both endpoints.
    let (mut producer, mut consumer) = unsafe {
        InboundRing::from_descriptor(
            48000,
            InboundPolicy::Local {
                squelch_delay_ms: 0,
            },
            &api,
        )
    }
    .unwrap();
    producer.local_epoch(2);
    consumer.local_epoch(2);
    assert_eq!(producer.write(&[0.25; 960]), Ok(960));
    assert_eq!(consumer.render_sample(), Ok(None));
    assert!(!consumer.fresh());
    let mut pcm = [1.0; 120];
    assert_eq!(consumer.render(&mut pcm), Ok(0));
    assert_eq!(pcm, [0.0; 120]);
}

#[test]
fn timed_consumer_matches_actual_pcm_counts_and_retains_long_source_coordinates() {
    for (generation, start) in [(0, 0), (7, u64::MAX - 1000)] {
        let (mut producer, mut timed) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
        let (mut reference_producer, mut reference) =
            InboundRing::open(8000, InboundPolicy::Echo).unwrap();
        assert!(timed.timing_available());
        assert_eq!(
            producer.write_tagged(&[0.25; 640], generation, start, &[]),
            Ok(640)
        );
        assert_eq!(
            reference_producer.write_tagged(&[0.25; 640], generation, start, &[]),
            Ok(640)
        );
        producer.finish().unwrap();
        reference_producer.finish().unwrap();
        let (mut positions, mut fractions, mut negative) = (0, false, false);
        for _ in 0..4608 {
            let actual = timed.render_timed_sample().unwrap();
            let mut pcm = [0.0];
            let real = reference.render(&mut pcm).unwrap();
            let provenance = actual.provenance.unwrap();
            assert_eq!(actual.sample.to_bits(), pcm[0].to_bits());
            assert_eq!(provenance.real, real != 0);
            if let Some(position) = provenance.position {
                positions += 1;
                assert_eq!(position.generation, generation);
                assert!(position.fraction_billionths < 1_000_000_000);
                fractions |= position.fraction_billionths != 0;
                negative |= position.negative;
                if start != 0 {
                    assert!(position.frame > u64::MAX - 1100);
                }
            }
        }
        assert!(positions > 3000);
        assert!(fractions);
        assert_eq!(negative, start == 0);
    }
}

#[test]
fn timed_consumer_does_not_consume_an_untimed_prefix_or_relabel_untagged_pcm() {
    // SAFETY: the complete copied finite prefix retains its original functions.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.struct_size =
            std::mem::offset_of!(ffi::rpcr3_descriptor, ring_consumer_render_sample_timed) as u32;
        let (mut producer, mut consumer) =
            InboundRing::from_descriptor(8000, InboundPolicy::Echo, Box::leak(Box::new(api)))
                .unwrap();
        assert_eq!(producer.write(&[0.25; 640]), Ok(640));
        producer.finish().unwrap();
        let before = consumer.observe().unwrap().available_samples;
        assert!(!consumer.timing_available());
        assert_eq!(consumer.render_timed_sample(), Err(RingError));
        assert_eq!(consumer.observe().unwrap().available_samples, before);
        let mut processed = crate::services::ProcessedPeer::new(consumer);
        assert!(!processed.source_timing_available());
        assert_eq!(PeerInput::render_timed_sample(&mut processed), None);
        assert_eq!(processed.available(), before);
        assert!(processed.render(&mut [0.0; 960]).unwrap() > 0);
    }
    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
    assert_eq!(producer.write(&[0.25; 640]), Ok(640));
    producer.finish().unwrap();
    for _ in 0..4000 {
        assert_eq!(
            consumer
                .render_timed_sample()
                .unwrap()
                .provenance
                .unwrap()
                .position,
            None
        );
    }
}

#[test]
fn phone_tagged_prefix_preserves_crossing_future_and_lookback_mutes() {
    for (start, end) in [(0, 320), (200, 320), (80, 240)] {
        let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
        let spans = [MuteSpan { start, end }];
        assert_eq!(producer.write_tagged(&[0.25; 320], 7, 0, &spans), Ok(160));
        assert_eq!((spans[0].start, spans[0].end), (start, end));
        assert_eq!(producer.write_tagged(&[0.25; 160], 7, 160, &spans), Ok(160));
        for packet in 2..8 {
            assert_eq!(
                producer.write_tagged(&[0.25; 160], 7, packet * 160, &[]),
                Ok(160)
            );
        }
        let (mut heard_muted, mut heard_clear) = (false, false);
        for _ in 0..3200 {
            let sample = consumer.render_timed_sample().unwrap();
            let timing = sample.provenance.unwrap();
            let Some(position) = timing.position.filter(|position| !position.negative) else {
                continue;
            };
            if position.frame >= start + 4 && position.frame + 4 < end {
                heard_muted = true;
                assert!(timing.muted);
                assert_eq!(sample.sample, 0.0);
            } else if position.frame > 32
                && (position.frame + 4 < start || position.frame > end + 4)
            {
                heard_clear = true;
                assert!(!timing.muted);
                assert!(sample.sample.abs() > 0.1);
            }
        }
        assert!((heard_muted, heard_clear) == (true, true));
    }
    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
    for packet in 0..2 {
        assert_eq!(
            producer.write_tagged(&[0.25; 160], 7, packet * 160, &[]),
            Ok(160)
        );
    }
    let lookback = [MuteSpan { start: 0, end: 100 }];
    assert_eq!(
        producer.write_tagged(&[0.25; 320], 7, 320, &lookback),
        Ok(160)
    );
    for packet in 3..8 {
        assert_eq!(
            producer.write_tagged(&[0.25; 160], 7, packet * 160, &[]),
            Ok(160)
        );
    }
    let mut heard = false;
    for _ in 0..960 {
        let sample = consumer.render_timed_sample().unwrap();
        let timing = sample.provenance.unwrap();
        if timing
            .position
            .is_some_and(|position| !position.negative && (32..80).contains(&position.frame))
        {
            heard = true;
            assert!(timing.muted);
            assert_eq!(sample.sample, 0.0);
        }
    }
    assert!(heard);
}

#[test]
fn phone_tagged_prefix_validates_the_original_offer_before_clipping() {
    for (source_start, start, end, count) in [
        (0, 200, 190, 1),
        (0, 0, 321, 1),
        (3000, 0, 100, 1),
        (u64::MAX - 200, 0, 0, 0),
        (0, 200, 320, 65),
    ] {
        let (mut producer, consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
        let spans = vec![MuteSpan { start, end }; count];
        assert_eq!(
            producer.write_tagged(&[0.25; 320], 7, source_start, &spans),
            Err(RingError)
        );
        assert_eq!(consumer.observe().unwrap().available_samples, 0);
    }
}

#[test]
fn phone_tagged_prefix_retries_after_zero_credit_without_advancing_source() {
    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
    for packet in 0..15 {
        assert_eq!(
            producer.write_tagged(&[0.25; 160], 7, packet * 160, &[]),
            Ok(160)
        );
    }
    let spans = [MuteSpan {
        start: 2400,
        end: 2720,
    }];
    assert_eq!(producer.write_tagged(&[0.25; 320], 7, 2400, &spans), Ok(0));
    assert_eq!(consumer.observe().unwrap().available_samples, 2400);
    assert!(consumer.render(&mut [0.0; 4096]).unwrap() > 0);
    assert_eq!(
        producer.write_tagged(&[0.25; 320], 7, 2400, &spans),
        Ok(160)
    );
    assert_eq!(
        producer.write_tagged(&[0.25; 160], 7, 2560, &spans),
        Ok(160)
    );
    let mut heard = false;
    for _ in 0..14_000 {
        let sample = consumer.render_timed_sample().unwrap();
        let timing = sample.provenance.unwrap();
        if timing
            .position
            .is_some_and(|position| !position.negative && (2404..2716).contains(&position.frame))
        {
            heard = true;
            assert!(timing.muted);
            assert_eq!(sample.sample, 0.0);
        }
    }
    assert!(heard);
}

#[test]
fn phone_discontinuity_waits_for_mute_credit_and_keeps_new_audio_audible() {
    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
    let generation = 7;
    assert_eq!(producer.retire_phone_media(generation, 0), Ok(Some(0)));
    assert_eq!(producer.gap(8), Ok(8));
    // A gap advances the ring even before the call has supplied tagged PCM.
    assert_eq!(producer.retire_phone_media(generation, 0), Ok(Some(8)));

    for start in (8..648).step_by(160) {
        assert_eq!(
            producer.write_tagged(&[0.25; 160], generation, start, &[]),
            Ok(160)
        );
    }
    // Hold the consumer. Publish individual retained intervals until the native
    // producer declines one, leaving later frames unmuted before the reset.
    assert!((8..520).step_by(2).any(|start| {
        producer
            .mute(
                generation,
                &[MuteSpan {
                    start,
                    end: start + 1,
                }],
            )
            .unwrap()
            == 0
    }));
    assert_eq!(producer.retire_phone_media(generation, 8), Ok(None));
    consumer.render_timed_sample().unwrap();
    let next = producer.retire_phone_media(generation, 8).unwrap().unwrap();
    assert_eq!(next, 648);
    for packet in 0..6 {
        assert_eq!(
            producer.write_tagged(&[-0.5; 160], generation, next + packet * 160, &[]),
            Ok(160)
        );
    }

    let mut saw_muted = false;
    let mut heard_fresh = false;
    for _ in 0..10_000 {
        let output = consumer.render_timed_sample().unwrap();
        let timing = output.provenance.unwrap();
        let Some(position) = timing
            .position
            .filter(|p| p.generation == generation && !p.negative)
        else {
            continue;
        };
        if (540..620).contains(&position.frame) {
            assert!(timing.muted);
            assert_eq!(output.sample, 0.0);
            saw_muted = true;
        }
        if (800..960).contains(&position.frame) {
            assert!(timing.real && !timing.muted);
            assert!(output.sample < -0.1);
            heard_fresh = true;
            break;
        }
    }
    assert!(saw_muted && heard_fresh);
}

#[test]
fn timed_phone_prefix_gap_mute_and_reset_keep_actual_source_provenance() {
    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
    assert_eq!(producer.write_tagged(&[0.25; 320], 7, 0, &[]), Ok(160));
    assert_eq!(producer.write_tagged(&[0.25; 160], 7, 160, &[]), Ok(160));
    let mute = [MuteSpan {
        start: 400,
        end: 420,
    }];
    for start in [320, 480] {
        let spans = if start == 320 { &mute[..] } else { &[] };
        assert_eq!(
            producer.write_tagged(&[0.25; 160], 7, start, spans),
            Ok(160)
        );
    }
    assert_eq!(producer.gap(8), Ok(8));
    for packet in 0..6 {
        assert_eq!(
            producer.write_tagged(&[0.5; 160], 7, 648 + packet * 160, &[]),
            Ok(160)
        );
    }
    let (mut gap, mut plc, mut muted) = (false, false, false);
    for _ in 0..10_000 {
        let output = consumer.render_timed_sample().unwrap();
        let source = output.provenance.unwrap();
        if source.gap {
            gap = true;
            assert!(source.position.is_some());
            plc |= source.plc && !source.real;
        }
        if source.muted {
            muted = true;
            assert_eq!(output.sample, 0.0);
        }
        if gap && plc && muted {
            break;
        }
    }
    assert!((gap, plc, muted) == (true, true, true));
    producer.signals().set_dtmf_muted(true);
    let output = consumer.render_timed_sample().unwrap();
    assert_eq!(output.sample, 0.0);
    assert!(output.provenance.unwrap().muted);
    producer.signals().set_dtmf_muted(false);
    consumer.reset().unwrap();
    assert_eq!(
        consumer
            .render_timed_sample()
            .unwrap()
            .provenance
            .unwrap()
            .position,
        None
    );
    for packet in 0..8 {
        assert_eq!(
            producer.write_tagged(&[0.75; 160], 8, 1000 + packet * 160, &[]),
            Ok(160)
        );
    }
    let mut mapped = 0;
    for _ in 0..960 {
        if let Some(position) = consumer
            .render_timed_sample()
            .unwrap()
            .provenance
            .unwrap()
            .position
        {
            mapped += 1;
            assert_eq!(position.generation, 8);
        }
    }
    assert!(mapped > 0);
}

#[test]
fn retired_timed_source_cannot_mark_the_current_receive_epoch_fresh() {
    use rpt_advanced_core::link::MediaIsolation;

    // A provider completion can still carry the previous decoder generation.
    let flags = ffi::RPCR3_TIMED_REAL | ffi::RPCR3_TIMED_POSITION_VALID;
    let (mut producer, mut consumer) = progress_timing_endpoints(flags, 7);
    let isolation = Arc::new(MediaIsolation::default());
    producer
        .signals()
        .reply_target()
        .bind_media_isolation(Arc::clone(&isolation));
    drop(isolation.hold().unwrap());
    assert_ne!(producer.epoch(), 0);
    assert_eq!(producer.write_tagged(&[0.25; 960], 1, 0, &[]), Ok(960));

    let retired = consumer.render_timed_sample().unwrap();
    let provenance = retired.provenance.unwrap();
    assert_eq!(provenance.position.unwrap().generation, 7);
    assert_eq!(retired.sample, 0.0);
    assert!(provenance.muted);
    assert!(!provenance.real);
    assert!(!consumer.fresh());

    let current = consumer.render_timed_sample().unwrap();
    let provenance = current.provenance.unwrap();
    assert_eq!(provenance.position.unwrap().generation, 1);
    assert!(current.sample > 0.1);
    assert!(provenance.real);
    assert!(!provenance.muted);
    assert!(consumer.fresh());
}

#[test]
fn late_phone_pcm_keeps_its_original_receipt_across_a_receive_epoch_change() {
    use rpt_advanced_core::link::MediaIsolation;

    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
    let isolation = Arc::new(MediaIsolation::default());
    producer
        .signals()
        .reply_target()
        .bind_media_isolation(Arc::clone(&isolation));
    drop(isolation.hold().unwrap());
    let offered = producer.epoch();
    assert_ne!(offered, 0);

    // The decoder's already-owned offer completes after the programme cut.
    drop(isolation.hold().unwrap());
    assert_ne!(producer.epoch(), offered);
    assert_eq!(
        producer.write_received_tagged(&[0.625; 160], 7, 0, &[], offered),
        Ok(160)
    );
    assert!(!consumer.fresh());

    for start in [160, 320, 480] {
        assert_eq!(producer.write_tagged(&[-0.5; 160], 7, start, &[]), Ok(160));
    }
    assert_eq!(producer.gap(8), Ok(8));
    for packet in 0..6 {
        assert_eq!(
            producer.write_tagged(&[-0.5; 160], 7, 648 + packet * 160, &[]),
            Ok(160)
        );
    }

    let (mut saw_late, mut heard_fresh, mut concealed) = (false, false, false);
    for _ in 0..10_000 {
        let sample = consumer.render_timed_sample().unwrap();
        let timing = sample.provenance.unwrap();
        let Some(position) = timing.position.filter(|position| !position.negative) else {
            continue;
        };
        assert_eq!(position.generation, 7);
        if position.frame < 160 {
            assert!(timing.muted && !timing.real);
            assert_eq!(sample.sample, 0.0);
            assert!(!consumer.fresh());
            saw_late = true;
        } else if timing.gap && timing.plc {
            assert!(!timing.real);
            assert!(consumer.fresh());
            concealed = true;
        } else if timing.real && sample.sample < -0.25 {
            heard_fresh = true;
        }
        if saw_late && heard_fresh && concealed {
            break;
        }
    }
    assert!(saw_late && heard_fresh && concealed);

    // A quiescent native source reset keeps the receive authorization epoch.
    let epoch = producer.epoch();
    consumer.reset().unwrap();
    let empty = consumer.render_timed_sample().unwrap();
    assert_eq!(empty.sample, 0.0);
    assert!(!empty.provenance.unwrap().real);
    assert_eq!(producer.epoch(), epoch);
    for packet in 0..10 {
        assert_eq!(
            producer.write_tagged(&[0.25; 160], 8, packet * 160, &[]),
            Ok(160)
        );
    }
    assert!((0..1920).any(|_| {
        let sample = consumer.render_timed_sample().unwrap();
        let timing = sample.provenance.unwrap();
        timing.real
            && timing
                .position
                .is_some_and(|position| position.generation == 8)
            && sample.sample > 0.1
    }));
}

#[test]
fn current_timed_phone_epoch_distinguishes_restart_padding_muted_loss_and_starvation() {
    use rpt_advanced_core::link::MediaIsolation;

    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
    let isolation = Arc::new(MediaIsolation::default());
    producer
        .signals()
        .reply_target()
        .bind_media_isolation(Arc::clone(&isolation));
    drop(isolation.hold().unwrap());
    let epoch = producer.epoch();
    assert_ne!(epoch, 0);

    // Discard an unplayed burst, then continue the same timestamped source.
    let packet = [0.5; 160];
    assert_eq!(producer.write_tagged(&packet, 7, 0, &[]), Ok(160));
    consumer.reset().unwrap();
    assert!(!consumer.fresh());
    for start in [160, 320, 480, 640] {
        assert_eq!(producer.write_tagged(&packet, 7, start, &[]), Ok(160));
    }
    assert_eq!(producer.gap(32), Ok(32));
    assert_eq!(
        producer.mute(
            7,
            &[MuteSpan {
                start: 808,
                end: 824,
            }],
        ),
        Ok(1)
    );
    for packet_index in 0..6 {
        assert_eq!(
            producer.write_tagged(&packet, 7, 832 + packet_index * 160, &[]),
            Ok(160)
        );
    }

    let (mut saw_padding, mut heard_speech, mut saw_muted_gap) = (false, false, false);
    for _ in 0..12_000 {
        let (sample, timing) = consumer.render_timed_sample_with_provenance().unwrap();
        if timing.zero_extension && consumer.native_real_count(0) != 0 {
            let position = timing.position.unwrap();
            assert_eq!(position.generation, 7);
            assert!(!position.negative && position.frame < 160);
            assert!(timing.muted && !timing.real);
            assert_eq!(sample, 0.0);
            assert!(!consumer.fresh());
            saw_padding = true;
        } else if timing.gap && timing.muted && timing.real {
            assert!(!timing.plc);
            assert_eq!(sample, 0.0);
            assert!(consumer.fresh());
            saw_muted_gap = true;
        } else if saw_muted_gap && timing.plc && timing.position.is_none() {
            assert!(saw_padding && heard_speech);
            assert!(!timing.muted && !timing.real);
            assert!(consumer.fresh());
            assert_eq!(producer.epoch(), epoch);
            return;
        } else if timing.real && sample > 0.25 {
            heard_speech = true;
        }
    }
    panic!("timed playout did not reach starvation after the muted gap");
}

#[test]
fn phone_ring_prepares_one_preroll_owner_and_bounded_source_prefixes() {
    for rate in [0, 7999, 48001] {
        assert!(InboundRing::open(rate, InboundPolicy::Phone).is_err());
    }
    for rate in [8000, 16000, 48000] {
        let (mut producer, consumer) = InboundRing::open(rate, InboundPolicy::Phone).unwrap();
        let observation = consumer.observe().unwrap();
        assert_eq!(observation.reserve_samples, u64::from(rate) * 160 / 1000);
        assert_eq!(observation.target_samples, observation.reserve_samples);
        assert_eq!(observation.capacity_samples, u64::from(rate) * 300 / 1000);
        let packet = rate as usize / 50;
        let input = vec![0.25; packet + 1];
        assert_eq!(producer.write(&input), Ok(packet));
        assert_eq!(consumer.observe().unwrap().available_samples, packet as u64);
        assert_eq!(producer.write(&input[packet..]), Ok(1));
        assert_eq!(producer.gap(packet as u64 + 1), Ok(packet as u64));
        assert_eq!(
            consumer.observe().unwrap().available_samples,
            (packet * 2 + 1) as u64
        );
    }
}

#[test]
fn phone_policy_survives_processing_into_the_common_link_audio_gate() {
    use crate::services::ProcessedPeer;
    use rpt_advanced_core::{
        audio::LinkAudioQueue,
        controller::{ControllerSettings, CourtesySettings, NodeController},
        link::{AudioPeer, LinkAudio, Mode, SourcePosition},
    };
    let (mut producer, consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
    for _ in 0..8 {
        assert_eq!(producer.write(&[0.25; 160]), Ok(160));
    }
    let (outbound, _) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let peer = AudioPeer::new(
        "200",
        Mode::TRANSCEIVE,
        ProcessedPeer::new(consumer),
        outbound,
        960,
        0,
    )
    .unwrap();
    let (mut links, _) = LinkAudio::new(vec![peer], 960).unwrap();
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
    let mut output = [0.0; 960];
    links
        .process(
            &mut controller,
            false,
            &mut output,
            SourcePosition::default(),
        )
        .unwrap();
    assert_eq!(
        links.active_count(),
        1,
        "phone reserve must not wait for ordinary 260ms priming"
    );
    assert!(output.iter().any(|sample| sample.abs() > 0.1));
}

#[test]
fn private_phone_audio_needs_its_live_call_and_keeps_public_link_identity_private() {
    use crate::services::ProcessedPeer;
    use rpt_advanced_core::{
        audio::LinkAudioQueue,
        controller::{ControllerSettings, CourtesySettings, NodeController},
        link::{
            AudioPeer, LinkAudio, Mode, PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource,
            SourcePosition,
        },
    };

    let source = PhoneSource::new(
        PhoneAccountId::new("private-account").unwrap(),
        1,
        PhoneCallId::new([4; 16]).unwrap(),
        2,
        3,
    )
    .unwrap();
    let call = PeerSignals::for_phone(source.clone());
    let reply = call.reply_target();
    let prepare = || {
        let (inbound, input) = InboundRing::redirected(8000, InboundPolicy::Phone, &reply).unwrap();
        let (output, _) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
        let slot = AudioPeer::for_phone(
            &source,
            &reply,
            Mode::TRANSCEIVE,
            ProcessedPeer::new(input),
            output,
            960,
        );
        (inbound, slot)
    };
    assert!(
        prepare().1.is_err(),
        "an authenticated provider call still needs mailbox admission"
    );
    assert!(call.authenticate_phone());
    let (mut input, slot) = prepare();
    input.signals().set_radio_keyed(true);
    let (mut graph, _dispatcher) = LinkAudio::new(vec![slot.unwrap()], 960).unwrap();
    let (mut node, _control) = NodeController::new(
        ControllerSettings {
            hang_ms: 0,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    for _ in 0..8 {
        assert_eq!(input.write(&[0.25; 160]), Ok(160));
    }
    let mut rf = [0.0; 960];
    assert!(
        graph
            .process(&mut node, false, &mut rf, SourcePosition::default())
            .unwrap()
    );
    assert!(rf.iter().any(|sample| sample.abs() > 0.1));
    assert_eq!(graph.status().last_keyed(), None);
    reply.retire();
    rf.fill(0.0);
    assert!(
        !graph
            .process(&mut node, false, &mut rf, SourcePosition::default())
            .unwrap()
    );
    assert_eq!(
        rf, [0.0; 960],
        "revocation fences speech still primed in the native ring"
    );
    assert_eq!(graph.active_count(), 0);
    assert_eq!(graph.status().last_keyed(), None);
}

#[test]
fn peer_preparation_reserves_one_maximum_callback_and_producer_write() {
    for (rate, reserve, target, capacity) in [(8000, 685, 2080, 6176), (48000, 4102, 12480, 16576)]
    {
        let (mut producer, mut consumer) = InboundRing::open(rate, InboundPolicy::Peer).unwrap();
        let observation = consumer.observe().unwrap();
        assert_eq!(observation.reserve_samples, reserve);
        assert_eq!(observation.target_samples, target);
        assert_eq!(observation.capacity_samples, capacity);
        assert_eq!(producer.write(&[0.25; 4096]), Ok(4096));
        assert_eq!(producer.write(&[0.5; 4097]), Err(RingError));
        assert_eq!(consumer.observe().unwrap().available_samples, 4096);
        let mut output = [0.5; 4097];
        assert_eq!(consumer.render(&mut output), Err(RingError));
        assert_eq!(consumer.observe().unwrap().available_samples, 4096);
        assert_eq!(output, [0.0; 4097]);
    }
}

impl InboundObserver {
    // Observe the same accepted prefix and finish token after the graph takes the consumer.
    pub(crate) fn test_finite_prefix(&self) -> (u64, u64, FinishState) {
        let token = self.0.finite.load(Ordering::Acquire);
        assert_ne!(token, 0);
        let accepted = self.0.writer_frame.load(Ordering::Relaxed);
        (accepted, token, self.0.finish_status(token).unwrap())
    }
}

#[test]
fn ingress_cursor_counts_only_the_native_accepted_prefix() {
    let samples = [0.25; 160];
    for gap in [false, true] {
        let (mut producer, consumer) = invalid_ingress_endpoints(gap, true);
        let rejected = if gap {
            producer.gap(samples.len() as u64)
        } else {
            producer.write(&samples).map(|n| n as u64)
        };
        assert_eq!(rejected, Err(RingError), "gap={gap}");
        assert_eq!(producer.0.writer_frame.load(Ordering::Relaxed), 0);
        assert_eq!(consumer.observe().unwrap().available_samples, 0);
    }
    for (script, first) in [(1, 0), (2, samples.len() / 2)] {
        let (mut producer, consumer) = scripted_push_endpoints(script);
        assert_eq!(producer.write(&samples), Ok(first));
        assert_eq!(
            producer.0.writer_frame.load(Ordering::Relaxed),
            first as u64
        );
        assert_eq!(producer.write(&samples[first..]), Ok(samples.len() - first));
        assert_eq!(
            producer.0.writer_frame.load(Ordering::Relaxed),
            samples.len() as u64
        );
        assert_eq!(consumer.observe().unwrap().available_samples, 160);
    }
}

#[test]
fn peer_gap_accepts_only_the_available_source_prefix() {
    let (mut producer, mut consumer) = InboundRing::open(48000, InboundPolicy::Peer).unwrap();
    for _ in 0..4 {
        assert_eq!(producer.write(&[0.25; 4096]), Ok(4096));
    }
    assert_eq!(producer.gap(4096), Ok(192));
    assert_eq!(consumer.observe().unwrap().available_samples, 16576);
    assert_eq!(producer.0.writer_frame.load(Ordering::Relaxed), 16576);
    assert_eq!(producer.gap(1), Ok(0));
    assert_eq!(producer.0.writer_frame.load(Ordering::Relaxed), 16576);
    assert_eq!(producer.gap(4097), Err(RingError));
    let mut output = [0.0; 4096];
    assert_eq!(consumer.render(&mut output), Ok(3916));
    assert_eq!(producer.gap(3904), Ok(3904));
    assert_eq!(producer.write(&[0.5; 64]), Ok(64));
}

#[test]
fn local_shortfall_is_silence_without_concealment_or_plc_delay() {
    let (mut producer, mut consumer) = InboundRing::open(
        48000,
        InboundPolicy::Local {
            squelch_delay_ms: 0,
        },
    )
    .unwrap();
    assert_eq!(producer.write(&[0.25; 4096]), Ok(4096));
    let mut output = [0.0; 4096];
    assert_eq!(consumer.render(&mut output), Ok(4096));
    // Intrinsic converter history starts at zero, independently of PLC.
    assert!(output[0].abs() < 0.001);
    assert!(
        output[3584..]
            .iter()
            .all(|sample| (*sample - 0.25).abs() < 0.001)
    );
    assert_eq!(consumer.render(&mut output), Ok(0));
    assert_eq!(output, [0.0; 4096]);
}

#[test]
fn finite_media_ring_accepts_source_rates_above_native_without_latency_target_or_plc() {
    let (mut producer, mut consumer) = InboundRing::open(96000, InboundPolicy::Media).unwrap();
    let observation = consumer.observe().unwrap();
    assert_eq!(observation.reserve_samples, 0);
    assert_eq!(observation.target_samples, 0);
    assert_eq!(observation.capacity_samples, 8192);
    assert_eq!(producer.write(&[0.25; 2048]), Ok(2048));

    let mut rendered = Vec::new();
    for _ in 0..2048 {
        if let Some(sample) = consumer.render_sample().unwrap() {
            rendered.push(sample);
        }
    }
    assert!(rendered.len() >= 900);
    assert!(
        rendered[256..]
            .iter()
            .all(|sample| (*sample - 0.25).abs() < 0.01)
    );
}

#[test]
fn peer_playout_has_plc_lookahead_without_counting_it_as_loss() {
    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Peer).unwrap();
    assert_eq!(producer.write(&[0.25; 2048]), Ok(2048));
    let mut output = [0.0; 960];
    assert_eq!(consumer.render(&mut output), Ok(780));
    assert_eq!(output[..180], [0.0; 180]);
    // Converter FIR startup is additional to the 180-sample PLC lookahead.
    // Continue real input long enough to observe settled audio.
    assert_eq!(consumer.render(&mut output), Ok(960));
    assert_eq!(consumer.render(&mut output), Ok(960));
    assert!(
        output[832..]
            .iter()
            .all(|sample| (*sample - 0.25).abs() < 0.001)
    );
    assert_eq!(consumer.observe().unwrap().missing_samples, 0);
}

#[test]
fn peer_tail_drains_before_courtesy_instead_of_replaying_on_next_burst() {
    use rpt_advanced_core::{
        audio::{LinkAudioQueue, PcmRead, PcmStreamReader},
        controller::{ControllerSettings, CourtesySettings, NodeController, PreparedMedia},
        link::{AudioPeer, LinkAudio, Mode},
    };

    struct Courtesy;
    impl PcmStreamReader for Courtesy {
        fn render(&mut self, output: &mut [f32]) -> PcmRead {
            output.fill(0.75);
            PcmRead::FinalSamples(output.len())
        }
    }
    let (mut producer, consumer) = InboundRing::open(8000, InboundPolicy::Peer).unwrap();
    let (outbound, _) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let peer = AudioPeer::new("200", Mode::TRANSCEIVE, consumer, outbound, 960, 0).unwrap();
    let (mut links, mut dispatcher) = LinkAudio::new(vec![peer], 960).unwrap();
    let courtesy = CourtesySettings {
        link: Some(PreparedMedia::new_stream(Box::new(Courtesy)).unwrap()),
        ..CourtesySettings::default()
    };
    let (mut controller, _control) = NodeController::new(
        ControllerSettings {
            hang_ms: 0,
            courtesy_delay_ms: 0,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        courtesy,
    )
    .unwrap();
    let mut output = [0.0; 960];
    for _ in 0..100 {
        assert_eq!(producer.write(&[0.25; 160]), Ok(160));
        output.fill(0.0);
        links
            .process(
                &mut controller,
                false,
                &mut output,
                rpt_advanced_core::link::SourcePosition::default(),
            )
            .unwrap();
        dispatcher.dispatch(1);
    }
    let mut tail_samples = 0;
    let mut courtesy_started = false;
    for _ in 0..25 {
        output.fill(0.0);
        links
            .process(
                &mut controller,
                false,
                &mut output,
                rpt_advanced_core::link::SourcePosition::default(),
            )
            .unwrap();
        dispatcher.dispatch(1);
        for &sample in &output {
            if sample > 0.6 {
                assert!(
                    tail_samples > 8_000,
                    "courtesy cut off buffered speech: {tail_samples} samples"
                );
                courtesy_started = true;
            } else if sample > 0.2 {
                assert!(!courtesy_started, "old speech followed the courtesy tone");
                tail_samples += 1;
            }
        }
    }
    assert!(
        courtesy_started,
        "concealment must not hold receive forever"
    );
    assert_eq!(links.active_count(), 0);
    assert_eq!(producer.write(&[-0.25; 160]), Ok(160));
    output.fill(0.0);
    links
        .process(
            &mut controller,
            false,
            &mut output,
            rpt_advanced_core::link::SourcePosition::default(),
        )
        .unwrap();
    // Allow the bounded FIR/PLC recovery transition, not a saved speech tail.
    assert!(output.iter().filter(|&&sample| sample > 0.2).count() < 480);
    dispatcher.dispatch(1);
    for _ in 0..4 {
        assert_eq!(producer.write(&[-0.25; 160]), Ok(160));
        output.fill(0.0);
        links
            .process(
                &mut controller,
                false,
                &mut output,
                rpt_advanced_core::link::SourcePosition::default(),
            )
            .unwrap();
        dispatcher.dispatch(1);
        assert!(output.iter().all(|&sample| sample < 0.2));
    }
    assert!(output.iter().sum::<f32>() / 960.0 < -0.2);
    assert_eq!(producer.observer().observe().unwrap().discarded_samples, 0);
}

/// Refuse the next radio redirect belonging to this exact live phone reply.
pub(crate) static REFUSE_PHONE_REDIRECT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub(super) fn refused_phone_redirect(
    descriptor: *const ffi::rpcr3_descriptor,
    policy: InboundPolicy,
    reply: &rpt_advanced_core::link::PeerReply,
) -> Result<Option<ffi::rpcr3_descriptor>, RingError> {
    if !matches!(policy, InboundPolicy::Phone)
        || REFUSE_PHONE_REDIRECT
            .compare_exchange(reply.identity(), 0, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return Ok(None);
    }
    // SAFETY: redirected supplies the provider's immutable descriptor, which
    // outlives the test. The copy only changes the one creation operation.
    let mut descriptor = unsafe { checked_descriptor(descriptor)? };
    descriptor.ring_create = Some(failed_create);
    Ok(Some(descriptor))
}

unsafe extern "C" fn failed_create(
    _: *const ffi::rpcr3_config,
    _: *mut *mut ffi::rpcr3_ring,
) -> i32 {
    -2 // RPCR3_NO_MEMORY
}
unsafe extern "C" fn empty_create(
    _: *const ffi::rpcr3_config,
    _: *mut *mut ffi::rpcr3_ring,
) -> i32 {
    0
}
unsafe extern "C" fn failed_push(
    _: *mut ffi::rpcr3_ring,
    _: *const f32,
    _: u64,
    _: *mut u64,
) -> i32 {
    -1
}
unsafe extern "C" fn failed_gap(_: *mut ffi::rpcr3_ring, _: u64, _: *mut u64) -> i32 {
    -1
}
unsafe extern "C" fn rejected_tagged(
    _: *mut ffi::rpcr3_ring,
    _: *const f32,
    offered: u64,
    _: u64,
    _: u64,
    _: *const ffi::rpcr3_mute_span,
    _: u32,
    accepted: *mut u64,
) -> i32 {
    let mode = PUSH_SCRIPT.get();
    unsafe {
        *accepted = if mode == 2 { offered + 1 } else { 0 };
    }
    if mode == 0 { -1 } else { 0 }
}
unsafe extern "C" fn rejected_finish(_: *mut ffi::rpcr3_ring, token: *mut u64) -> i32 {
    unsafe {
        *token = 0;
    }
    if PUSH_SCRIPT.with(|mode| mode.get()) == 0 {
        -1
    } else {
        0
    }
}
unsafe extern "C" fn scripted_finish_status(
    _: *const ffi::rpcr3_ring,
    _: u64,
    status: *mut u32,
) -> i32 {
    let mode = PUSH_SCRIPT.with(|mode| mode.get()) as u32;
    unsafe {
        *status = mode;
    }
    if mode == 4 { -1 } else { 0 }
}
unsafe extern "C" fn overreported_push(
    _: *mut ffi::rpcr3_ring,
    _: *const f32,
    count: u64,
    accepted: *mut u64,
) -> i32 {
    unsafe { *accepted = count + 1 };
    0
}
unsafe extern "C" fn overreported_gap(
    _: *mut ffi::rpcr3_ring,
    count: u64,
    accepted: *mut u64,
) -> i32 {
    unsafe { *accepted = count + 1 };
    0
}
unsafe extern "C" fn pending_overreported_gap(
    _: *mut ffi::rpcr3_ring,
    count: u64,
    accepted: *mut u64,
) -> i32 {
    let call = GAP_CALLS.with(|calls| calls.replace(calls.get() + 1));
    unsafe { *accepted = if call == 0 { 0 } else { count + 1 } };
    0
}
unsafe extern "C" fn failed_render(
    _: *mut ffi::rpcr3_ring,
    _: *mut f32,
    _: u64,
    _: *mut u64,
) -> i32 {
    -1
}
unsafe extern "C" fn failed_render_sample(
    _: *mut ffi::rpcr3_ring,
    _: *mut f32,
    _: *mut bool,
) -> i32 {
    -1
}

static SAMPLE_THEN_FAIL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
unsafe extern "C" fn sample_then_fail_render(
    _: *mut ffi::rpcr3_ring,
    sample: *mut f32,
    real: *mut bool,
) -> i32 {
    if SAMPLE_THEN_FAIL.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
        unsafe {
            *sample = 0.25 / RING_HEADROOM;
            *real = true;
        }
        0
    } else {
        -1
    }
}
unsafe extern "C" fn failed_observe(
    _: *const ffi::rpcr3_ring,
    _: *mut ffi::rpcr3_observation,
) -> i32 {
    -1
}
unsafe extern "C" fn failed_output_delay(_: *const ffi::rpcr3_ring, _: *mut u64) -> i32 {
    -1
}
unsafe extern "C" fn failed_reset(_: *mut ffi::rpcr3_ring) -> i32 {
    -1
}
unsafe extern "C" fn scripted_push(
    ring: *mut ffi::rpcr3_ring,
    samples: *const f32,
    count: u64,
    accepted: *mut u64,
) -> i32 {
    let call = PUSH_CALLS.with(|calls| {
        let call = calls.get();
        calls.set(call + 1);
        call
    });
    let mode = PUSH_SCRIPT.with(std::cell::Cell::get);
    let code = match (mode, call) {
        (1, 0) => {
            unsafe { *accepted = 0 };
            0
        }
        (2, 0) => unsafe { PUSH_CALLBACK.get().unwrap()(ring, samples, count / 2, accepted) },
        (3, 1) => -1,
        (5, 1) => unsafe { PUSH_CALLBACK.get().unwrap()(ring, samples, count / 2, accepted) },
        _ => unsafe { PUSH_CALLBACK.get().unwrap()(ring, samples, count, accepted) },
    };
    PUSH_CANCEL.with(|cancel| {
        if let Some((target, generation, target_call)) = cancel.get() {
            if target_call == call {
                // SAFETY: the test installs this pointer for a synchronous run_job call and clears it here.
                unsafe { (*target).store(generation, std::sync::atomic::Ordering::Release) };
                cancel.set(None);
            }
        }
    });
    code
}

pub(crate) fn cancel_on_push_open(
    _: u32,
    _: InboundPolicy,
) -> Result<(InboundProducer, InboundConsumer), RingError> {
    scripted_cancel_on_push_endpoints()
}

pub(crate) fn set_cancel_on_push(
    cancelled: &std::sync::atomic::AtomicU64,
    generation: u64,
    call: usize,
    partial: bool,
) {
    let mode = if partial { 5 } else { 4 };
    PUSH_CALLS.with(|calls| calls.set(0));
    PUSH_SCRIPT.with(|script| script.set(mode));
    PUSH_CANCEL.with(|cancel| cancel.set(Some((cancelled, generation, call))));
}

pub(crate) fn set_cancel_on_failed_push(
    cancelled: &std::sync::atomic::AtomicU64,
    generation: u64,
    call: usize,
) {
    PUSH_CALLS.with(|calls| calls.set(0));
    PUSH_SCRIPT.with(|script| script.set(3));
    PUSH_CANCEL.with(|cancel| cancel.set(Some((cancelled, generation, call))));
}

fn scripted_cancel_on_push_endpoints() -> Result<(InboundProducer, InboundConsumer), RingError> {
    // SAFETY: install a copied immutable descriptor; the thread-local cancellation target remains
    // valid for the synchronous producer callback in the owning worker test.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        let _ = PUSH_CALLBACK.set(api.ring_producer_push.unwrap());
        api.ring_producer_push = Some(scripted_push);
        InboundRing::from_descriptor(48000, InboundPolicy::Media, Box::leak(Box::new(api)))
    }
}

#[test]
fn malformed_ring_tables_and_failed_operations_never_publish_or_retain_invalid_audio() {
    // SAFETY: real immutable released descriptor; modified copies are retained for process lifetime.
    unsafe {
        assert!(InboundRing::from_descriptor(8000, InboundPolicy::Peer, ptr::null()).is_err());
        for rate in [0, 48001] {
            assert!(InboundRing::open(rate, InboundPolicy::Peer).is_err());
        }
        for rate in [0, 7999, 192001] {
            assert!(InboundRing::open(rate, InboundPolicy::Media).is_err());
        }
        for squelch_delay_ms in [301, u64::MAX] {
            assert!(InboundRing::open(48000, InboundPolicy::Local { squelch_delay_ms }).is_err());
        }
        let original = *ffi::rpcr3_descriptor();
        for case in 0..20 {
            let mut api = original;
            match case {
                0 => api.struct_size = 8,
                1 => api.abi_version = 2,
                2 => api.capability_name = ptr::null(),
                3 => api.capability_name = c"other".as_ptr(),
                4 => api.ring_create = None,
                5 => api.ring_destroy = None,
                6 => api.ring_producer_push = None,
                7 => api.ring_consumer_render = None,
                8 => api.ring_observe = None,
                9 => api.ring_create = Some(failed_create),
                10 => api.ring_create = Some(empty_create),
                11 => api.ring_consumer_reset = None,
                12 => api.ring_consumer_render_sample = None,
                13 => api.ring_output_delay = None,
                14 => api.ring_producer_gap = None,
                15 => api.ring_finish_status = None,
                16 => api.ring_producer_push_tagged = None,
                17 => api.ring_producer_mute = None,
                18 => api.ring_producer_push_tagged = None,
                _ => api.ring_producer_mute = None,
            }
            let policy = if case < 15 {
                InboundPolicy::Peer
            } else if case < 18 {
                InboundPolicy::Echo
            } else {
                InboundPolicy::Local {
                    squelch_delay_ms: 160,
                }
            };
            assert!(InboundRing::from_descriptor(8000, policy, Box::leak(Box::new(api))).is_err());
        }
        let mut api = original;
        api.ring_producer_push = Some(failed_push);
        api.ring_consumer_render = Some(failed_render);
        api.ring_observe = Some(failed_observe);
        api.ring_output_delay = Some(failed_output_delay);
        api.ring_consumer_reset = Some(failed_reset);
        let (mut producer, mut consumer) =
            InboundRing::from_descriptor(8000, InboundPolicy::Peer, Box::leak(Box::new(api)))
                .unwrap();
        assert!(producer.write(&[0.5]).is_err());
        let mut samples = [0.5; 8];
        assert!(consumer.render(&mut samples).is_err());
        assert_eq!(samples, [0.0; 8]);
        assert!(consumer.observe().is_err());
        assert_eq!(PeerInput::available(&consumer), 0);
        assert!(PeerInput::render(&mut consumer, &mut samples).is_none());
        assert_eq!(PeerInput::source_rate(&consumer), 8000);
        assert!(std::ptr::eq(
            PeerInput::signals(&consumer),
            producer.signals()
        ));
        assert!(producer.observer().observe().is_err());
        assert_eq!(producer.output_delay_samples(), Err(RingError));
        assert_eq!(consumer.reset(), Err(RingError));
        let (mut producer, consumer) = InboundRing::open(8000, InboundPolicy::Phone).unwrap();
        assert_eq!(producer.write(&[]), Ok(0));
        assert_eq!(producer.finish(), Err(RingError));
        assert_eq!(PeerInput::available(&consumer), 0);
    }
}

#[test]
fn ordinary_peer_finishes_below_startup_and_accepts_one_fresh_next_burst() {
    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Peer).unwrap();
    let mut prior = 0;
    for amplitude in [0.5, -0.5] {
        // 64 ms of source audio is below the Peer ring's startup reserve.
        assert_eq!(producer.write(&[amplitude; 512]), Ok(512));
        let mut output = [1.0; 960];
        assert_eq!(consumer.render(&mut output), Ok(0));
        assert_eq!(output, [0.0; 960]);

        let token = producer
            .finish()
            .expect("ordinary Peer ring supports finite finish");
        assert!(token > prior);
        assert_eq!(producer.finish_status(token), Ok(FinishState::Pending));
        let mut heard = false;
        for _ in 0..10 {
            consumer.render(&mut output).unwrap();
            heard |= output.iter().any(|sample| sample * amplitude > 0.05);
            if producer.finish_status(token) == Ok(FinishState::Drained) {
                break;
            }
        }
        assert!(heard, "the accepted finite prefix must reach the renderer");
        assert_eq!(producer.finish_status(token), Ok(FinishState::Drained));
        assert_eq!(producer.observer().observe().unwrap().missing_samples, 0);
        prior = token;
    }
}

#[test]
fn finite_and_tagged_ring_failures_do_not_publish_success_or_played_audio() {
    // SAFETY: copied descriptors retain the real provider allocation lifecycle;
    // only the returned operation status/metadata is controlled in this test.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.ring_producer_push_tagged = Some(rejected_tagged);
        api.ring_producer_finish = Some(rejected_finish);
        api.ring_finish_status = Some(scripted_finish_status);
        let (mut producer, _) =
            InboundRing::from_descriptor(8000, InboundPolicy::Echo, Box::leak(Box::new(api)))
                .unwrap();
        for (mode, expected) in [(0, Err(RingError)), (1, Ok(0)), (2, Err(RingError))] {
            PUSH_SCRIPT.with(|script| script.set(mode));
            assert_eq!(producer.write_tagged(&[0.25], 1, 0, &[]), expected);
            assert_eq!(producer.0.writer_frame.load(Ordering::Relaxed), 0);
            assert_eq!(producer.finish(), Err(RingError));
        }
        for (mode, expected) in [
            (0, Ok(FinishState::Pending)),
            (1, Ok(FinishState::Drained)),
            (2, Ok(FinishState::Cancelled)),
            (3, Ok(FinishState::Failed)),
            (4, Err(RingError)),
            (5, Err(RingError)),
        ] {
            PUSH_SCRIPT.with(|script| script.set(mode));
            assert_eq!(producer.finish_status(1), expected);
        }
    }
}

pub(crate) fn failed_endpoints() -> (InboundProducer, InboundConsumer) {
    // SAFETY: retain a copied released descriptor and its real create/destroy pair.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.ring_producer_push = Some(failed_push);
        api.ring_consumer_render = Some(failed_render);
        api.ring_observe = Some(failed_observe);
        InboundRing::from_descriptor(48000, InboundPolicy::Peer, Box::leak(Box::new(api))).unwrap()
    }
}

pub(crate) fn failed_finish_status_endpoints() -> (InboundProducer, InboundConsumer) {
    // Retain real allocation, publication and finite tokens; fail only status.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        PUSH_SCRIPT.with(|mode| mode.set(3));
        api.ring_finish_status = Some(scripted_finish_status);
        InboundRing::from_descriptor(8000, InboundPolicy::Echo, Box::leak(Box::new(api))).unwrap()
    }
}

pub(crate) fn refused_tagged_ingress_endpoints() -> (InboundProducer, InboundConsumer) {
    // Keep the released ring's ownership and conversion callbacks.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        PUSH_SCRIPT.with(|mode| mode.set(0));
        api.ring_producer_push_tagged = Some(rejected_tagged);
        InboundRing::from_descriptor(8000, InboundPolicy::Echo, Box::leak(Box::new(api))).unwrap()
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn refused_tagged_phone_ingress(
    reply: &rpt_advanced_core::link::PeerReply,
) -> (InboundProducer, InboundConsumer) {
    // SAFETY: retain the released create/destroy pair and all original callbacks
    // except the owned ring's signed write refusal.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        PUSH_SCRIPT.with(|mode| mode.set(0));
        api.ring_producer_push_tagged = Some(rejected_tagged);
        InboundRing::receiver_from_descriptor(
            8000,
            InboundPolicy::Phone,
            Box::leak(Box::new(api)),
            PeerSignals::redirected(reply),
        )
        .unwrap()
    }
}

thread_local! {
    static REFUSE_TIMED_SAMPLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static AFTER_REAL_BLOCK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn after_next_receive_block(callback: impl FnOnce() + 'static) {
    AFTER_REAL_BLOCK.set(Some(Box::new(callback)));
}

pub(crate) fn refuse_next_receive_timed_sample() {
    REFUSE_TIMED_SAMPLE.set(true);
}

pub(crate) fn progress_timing_endpoints(
    flags: u32,
    generation: u64,
) -> (InboundProducer, InboundConsumer) {
    thread_local! {
        static FIRST_SAMPLE: std::cell::Cell<Option<(u32, u64)>> = const { std::cell::Cell::new(None) };
    }
    unsafe extern "C" fn timed(
        _: *mut ffi::rpcr3_ring,
        sample: *mut f32,
        timing: *mut ffi::rpcr3_timed_sample_v1,
    ) -> i32 {
        let first = FIRST_SAMPLE.take();
        let (flags, generation) =
            first.unwrap_or((ffi::RPCR3_TIMED_REAL | ffi::RPCR3_TIMED_POSITION_VALID, 1));
        // SAFETY: the concrete ring consumer lends these complete output records.
        unsafe {
            *sample = if first.is_some() { -0.25 } else { 0.25 } / RING_HEADROOM;
            (*timing).flags = flags;
            (*timing).generation = generation;
            (*timing).source_frame = u64::from(first.is_none());
        }
        0
    }

    FIRST_SAMPLE.set(Some((flags, generation)));
    // SAFETY: allocation, destruction and stamped writes use the real provider.
    let mut api = unsafe { *ffi::rpcr3_descriptor() };
    api.ring_consumer_render_sample_timed = Some(timed);
    unsafe { InboundRing::from_descriptor(48000, InboundPolicy::Media, &api) }.unwrap()
}

pub(crate) fn receive_render_endpoints() -> (InboundProducer, InboundConsumer, impl FnOnce()) {
    thread_local! {
        static UNAVAILABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    unsafe extern "C" fn render(
        ring: *mut ffi::rpcr3_ring,
        output: *mut f32,
        frames: u64,
        real: *mut u64,
    ) -> i32 {
        if UNAVAILABLE.with(std::cell::Cell::get) {
            return -1;
        }
        // The released ring owns conversion state and receives the original arguments.
        let code = unsafe {
            (*ffi::rpcr3_descriptor()).ring_consumer_render.unwrap()(ring, output, frames, real)
        };
        // SAFETY: the successful callback initialized the consumer's real-frame count.
        if code == 0
            && unsafe { *real } != 0
            && let Some(callback) = AFTER_REAL_BLOCK.take()
        {
            callback();
        }
        code
    }

    unsafe extern "C" fn timed(
        ring: *mut ffi::rpcr3_ring,
        sample: *mut f32,
        timing: *mut ffi::rpcr3_timed_sample_v1,
    ) -> i32 {
        if REFUSE_TIMED_SAMPLE.replace(false) {
            return -1;
        }
        // SAFETY: the consumer supplies the original live handle and complete output records.
        unsafe {
            (*ffi::rpcr3_descriptor())
                .ring_consumer_render_sample_timed
                .unwrap()(ring, sample, timing)
        }
    }

    REFUSE_TIMED_SAMPLE.set(false);
    UNAVAILABLE.with(|status| status.set(false));
    let (producer, consumer) = unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.ring_consumer_render = Some(render);
        api.ring_consumer_render_sample_timed = Some(timed);
        InboundRing::from_descriptor(8000, InboundPolicy::Echo, Box::leak(Box::new(api))).unwrap()
    };
    (producer, consumer, || {
        UNAVAILABLE.with(|status| status.set(true))
    })
}

pub(crate) fn invalid_ingress_endpoints(
    gap: bool,
    overreported: bool,
) -> (InboundProducer, InboundConsumer) {
    // SAFETY: the copied table retains its real create/destroy pair and lives for the test.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        if gap {
            api.ring_producer_gap = Some(if overreported {
                overreported_gap
            } else {
                failed_gap
            });
        } else {
            api.ring_producer_push = Some(if overreported {
                overreported_push
            } else {
                failed_push
            });
        }
        InboundRing::from_descriptor(48000, InboundPolicy::Peer, Box::leak(Box::new(api))).unwrap()
    }
}

pub(crate) fn pending_overreported_gap_endpoints() -> (InboundProducer, InboundConsumer) {
    // SAFETY: the copied table retains its real allocation lifecycle for this test.
    unsafe {
        GAP_CALLS.with(|calls| calls.set(0));
        let mut api = *ffi::rpcr3_descriptor();
        api.ring_producer_gap = Some(pending_overreported_gap);
        InboundRing::from_descriptor(48000, InboundPolicy::Peer, Box::leak(Box::new(api))).unwrap()
    }
}

pub(crate) fn delayed_mute_endpoints(fail: bool) -> (InboundProducer, InboundConsumer) {
    unsafe extern "C" fn mute(
        ring: *mut ffi::rpcr3_ring,
        generation: u64,
        spans: *const MuteSpan,
        count: u32,
        accepted: *mut u32,
    ) -> i32 {
        unsafe { *accepted = 0 };
        let call = PUSH_CALLS.with(|calls| calls.replace(calls.get() + 1));
        if PUSH_SCRIPT.with(|mode| mode.get()) == 7 {
            -1
        } else if call < 2 {
            0
        } else {
            unsafe { MUTE_CALLBACK.get().unwrap()(ring, generation, spans, count, accepted) }
        }
    }
    // SAFETY: retain real ring ownership; only metadata credit is delayed.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        let _ = MUTE_CALLBACK.set(api.ring_producer_mute.unwrap());
        PUSH_CALLS.with(|calls| calls.set(0));
        PUSH_SCRIPT.with(|mode| mode.set(if fail { 7 } else { 6 }));
        api.ring_producer_mute = Some(mute);
        InboundRing::from_descriptor(8000, InboundPolicy::Echo, Box::leak(Box::new(api))).unwrap()
    }
}

pub(crate) fn failed_output_delay_endpoints() -> (InboundProducer, InboundConsumer) {
    // SAFETY: retain a copied descriptor and its real allocation lifecycle for this test.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.ring_output_delay = Some(failed_output_delay);
        InboundRing::from_descriptor(48000, InboundPolicy::Media, Box::leak(Box::new(api))).unwrap()
    }
}

pub(crate) fn failed_regeneration_push_endpoints() -> (RegenerationWriter, InboundConsumer) {
    // SAFETY: the copied descriptor retains its released create/destroy pair for this test.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.ring_producer_push_tagged = Some(rejected_tagged);
        InboundRing::regeneration_from_descriptor(Box::leak(Box::new(api))).unwrap()
    }
}

fn scripted_push_endpoints(mode: usize) -> (InboundProducer, InboundConsumer) {
    // SAFETY: copy the process-lifetime provider table and delegate successful writes to it.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        let _ = PUSH_CALLBACK.set(api.ring_producer_push.unwrap());
        PUSH_CALLS.with(|calls| calls.set(0));
        PUSH_SCRIPT.with(|script| script.set(mode));
        api.ring_producer_push = Some(scripted_push);
        InboundRing::from_descriptor(48000, InboundPolicy::Media, Box::leak(Box::new(api))).unwrap()
    }
}

pub(crate) fn zero_then_push_endpoints() -> (InboundProducer, InboundConsumer) {
    scripted_push_endpoints(1)
}

pub(crate) fn partial_then_push_endpoints() -> (InboundProducer, InboundConsumer) {
    scripted_push_endpoints(2)
}

pub(crate) fn fail_after_initial_push_endpoints() -> (InboundProducer, InboundConsumer) {
    scripted_push_endpoints(3)
}

pub(crate) fn sample_then_fail_consumer() -> InboundConsumer {
    // SAFETY: retain the descriptor and use its real allocation lifecycle around the test callback.
    unsafe {
        SAMPLE_THEN_FAIL.store(0, std::sync::atomic::Ordering::Relaxed);
        let mut api = *ffi::rpcr3_descriptor();
        api.ring_consumer_render_sample = Some(sample_then_fail_render);
        api.ring_consumer_render_prefix = Some(prefix_then_fail);
        InboundRing::from_descriptor(48000, InboundPolicy::Media, Box::leak(Box::new(api)))
            .unwrap()
            .1
    }
}

pub(crate) fn failed_sample_consumer() -> InboundConsumer {
    // SAFETY: retain a copied released descriptor and its real create/destroy pair.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.ring_consumer_render_sample = Some(failed_render_sample);
        api.ring_consumer_render_prefix = Some(reject_prefix);
        InboundRing::from_descriptor(48000, InboundPolicy::Media, Box::leak(Box::new(api)))
            .unwrap()
            .1
    }
}

#[test]
fn released_ring_endpoints_publish_render_and_report_their_generation() {
    let (mut producer, mut consumer) = InboundRing::open(8000, InboundPolicy::Peer).unwrap();
    let observer = producer.observer();
    let same = producer.observer();
    let (other, _) = InboundRing::open(8000, InboundPolicy::Peer).unwrap();
    assert!(observer.same_generation(&same));
    assert!(!observer.same_generation(&other.observer()));
    assert_eq!(observer.rate(), 8000);
    assert!(matches!(observer.policy(), InboundPolicy::Peer));
    assert_eq!(producer.rate(), 8000);
    assert!(std::ptr::eq(observer.signals(), producer.signals()));

    assert_eq!(producer.write(&[0.25; 160]), Ok(160));
    assert!(producer.output_delay_samples().is_ok());
    let mut output = [0.0; 960];
    assert!(consumer.render(&mut output).is_ok());
    assert_eq!(consumer.reset(), Ok(()));
    assert_eq!(observer.observe().unwrap().available_samples, 0);
}

#[test]
fn sample_render_reports_shared_ring_failure() {
    // SAFETY: the copied descriptor and its callback remain alive through the endpoint drop.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.ring_consumer_render_sample = Some(failed_render_sample);
        api.ring_consumer_render_prefix = Some(reject_prefix);
        let (_, mut consumer) =
            InboundRing::from_descriptor(48000, InboundPolicy::Peer, Box::leak(Box::new(api)))
                .unwrap();
        assert!(consumer.render_sample().is_err());
    }
}

#[test]
fn peer_input_single_sample_maps_real_pcm_and_provider_error() {
    let mut consumer = sample_then_fail_consumer();
    assert_eq!(PeerInput::render_sample(&mut consumer), Some(0.25));
    assert_eq!(PeerInput::render_sample(&mut consumer), None);
    unsafe extern "C" fn rendered(
        _: *mut ffi::rpcr3_ring,
        sample: *mut f32,
        real: *mut bool,
    ) -> i32 {
        unsafe {
            *sample = 0.25 / RING_HEADROOM;
            *real = true;
        }
        0
    }
    // SAFETY: retain the released create/destroy pair around one successful render.
    let (producer, mut consumer) = unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.ring_consumer_render_sample = Some(rendered);
        InboundRing::from_descriptor(48000, InboundPolicy::Peer, Box::leak(Box::new(api))).unwrap()
    };
    producer.signals().set_dtmf_muted(true);
    assert_eq!(PeerInput::render_sample(&mut consumer), Some(0.0));
}

/// Borrow a retained test descriptor around the real local ring lifecycle.
///
/// # Safety
/// The descriptor and callbacks remain valid until both returned endpoints drop.
pub(crate) unsafe fn local_with_descriptor(
    api: *const ffi::rpcr3_descriptor,
    delay: u64,
) -> (InboundProducer, InboundConsumer) {
    // SAFETY: the test caller supplies the retained descriptor promised above.
    unsafe {
        InboundRing::from_descriptor(
            48000,
            InboundPolicy::Local {
                squelch_delay_ms: delay,
            },
            api,
        )
    }
    .unwrap()
}

#[test]
fn round2_untimed_sdk_preserves_ordinary_playback_but_refuses_mute_capable_ingress() {
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.struct_size =
            std::mem::offset_of!(ffi::rpcr3_descriptor, ring_consumer_render_sample_timed) as u32;
        let table = Box::leak(Box::new(api));
        let (mut producer, mut reader) =
            InboundRing::from_descriptor(8000, InboundPolicy::Echo, table).unwrap();
        assert_eq!(producer.write(&[0.4; 640]), Ok(640));
        producer.finish().unwrap();
        assert!(reader.render(&mut [0.; 960]).unwrap() > 0);
        for policy in [
            InboundPolicy::Peer,
            InboundPolicy::Echo,
            InboundPolicy::Phone,
            InboundPolicy::Local {
                squelch_delay_ms: 0,
            },
        ] {
            assert!(
                InboundRing::receiver_from_descriptor(8000, policy, table, PeerSignals::new())
                    .is_err()
            );
        }
    }
}

#[test]
fn direct_peer_ring_meter_follows_the_native_mixer_sample_clock() {
    use crate::services::ProcessedPeer;
    use rpt_advanced_core::{
        audio::LinkAudioQueue,
        controller::{ControllerSettings, CourtesySettings, NodeController},
        link::{AudioPeer, LinkAudio, Mode, SourcePosition},
    };

    let (mut producer, consumer) = InboundRing::open(8_000, InboundPolicy::Echo).unwrap();
    let observer = producer.observer();
    let input = ProcessedPeer::new(consumer).with_native_ingress();
    let (outbound, _) = LinkAudioQueue::new(960, 64).unwrap().into_endpoints();
    let peer = AudioPeer::new("200", Mode::TRANSCEIVE, input, outbound, 960, 0).unwrap();
    let (mut links, _) = LinkAudio::new(vec![peer], 960).unwrap();
    let (mut controller, _) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();

    assert_eq!(producer.write(&[0.25; 1_280]), Ok(1_280));
    producer.finish().unwrap();
    for block in 0..5 {
        links
            .process(
                &mut controller,
                false,
                &mut [0.0; 960],
                SourcePosition {
                    generation: 19,
                    sample: 96_000 + block * 960,
                    stream: 4,
                    born_ns: Some(3_000_000_000 + block * 20_000_000),
                },
            )
            .unwrap();
    }
    let ingress = observer.native_ingress().unwrap();
    assert_eq!(ingress.graph_generation, Some(19));
    let meter = ingress.ring_output.measurement.unwrap();
    assert!(!ingress.dsp_output.available);
    assert_eq!((meter.source_generation, meter.end_sample), (4, 100_800));
    assert_eq!(meter.monotonic_ms, 3_100);
    assert_eq!(meter.valid_samples, 4_800);
    assert!(meter.peak_dbfs.unwrap() > -20.0);
}

#[test]
fn resampled_peaks_are_bounded_without_flattening_the_waveform() {
    for (rate, policy) in [
        (8_000, InboundPolicy::Peer),
        (16_000, InboundPolicy::Peer),
        (48_000, InboundPolicy::Peer),
        (8_000, InboundPolicy::Echo),
        (8_000, InboundPolicy::Phone),
        (
            48_000,
            InboundPolicy::Local {
                squelch_delay_ms: 0,
            },
        ),
        (22_050, InboundPolicy::Media),
        (44_100, InboundPolicy::Media),
    ] {
        let (mut full, mut high) = InboundRing::open(rate, policy).unwrap();
        let (mut quiet, mut reference) = InboundRing::open(rate, policy).unwrap();
        // Float Opus can exceed unity before conversion. Integer-decoded speech
        // can have sub-rail source samples and over-unity interpolated peaks.
        let amplitude = if rate == 48_000 { 1.25 } else { 0.9375 };
        let frames = if matches!(policy, InboundPolicy::Phone) {
            1920
        } else {
            5120
        };
        let wave: Vec<_> = (0..frames)
            .map(|i| if i % 16 < 8 { amplitude } else { -amplitude })
            .collect();
        let low: Vec<_> = wave.iter().map(|x| x * 0.25).collect();
        for (producer, pcm) in [(&mut full, &wave), (&mut quiet, &low)] {
            for (i, block) in pcm.chunks(160).enumerate() {
                assert_eq!(
                    producer.write_tagged(block, 1, (i * 160) as u64, &[]),
                    Ok(block.len())
                );
            }
        }

        let mut actual = [0.0; 960];
        let mut expected = [0.0; 960];
        assert_eq!(high.render(&mut actual), reference.render(&mut expected));
        for sample in &mut expected {
            *sample *= 4.0;
        }
        let peak = expected.iter().map(|v| v.abs()).fold(0.0_f32, f32::max);
        assert!(peak > 1.01, "{rate} Hz reference peak {peak}");
        let mut guard = rpt_advanced_core::audio::PeakGuard::new(48_000);
        guard.apply(&mut expected);
        for (a, b) in actual.iter().zip(expected) {
            assert!(
                a.abs() <= 1.0 && (a - b).abs() < 0.00002,
                "{rate} Hz: {a} vs {b}"
            );
        }

        // A scalar reader has no next sample to inspect. Its soft knee
        // preserves rising peaks and still releases gain from the bulk read.
        let scalar_expected = |raw: f32| {
            let magnitude = raw.abs();
            if magnitude <= 0.95 {
                raw
            } else {
                (1.0 - 0.0025 / (0.05 + magnitude - 0.95)).copysign(raw)
            }
        };
        for _ in 0..256 {
            let sample = high.render_sample().unwrap().unwrap();
            let mut expected = [scalar_expected(
                reference.render_sample().unwrap().unwrap() * 4.0,
            )];
            guard.apply(&mut expected);
            assert!(sample.abs() <= 1.0 && (sample - expected[0]).abs() < 0.00002);
            let sample = high.render_timed_sample().unwrap();
            let quiet = reference.render_timed_sample().unwrap();
            assert_eq!(sample.provenance, quiet.provenance);
            let mut expected = [scalar_expected(quiet.sample * 4.0)];
            guard.apply(&mut expected);
            assert!(sample.sample.abs() <= 1.0 && (sample.sample - expected[0]).abs() < 0.00002);
        }
    }
}

#[test]
fn resampler_input_retains_linear_pcm_and_smoothly_bounds_extreme_float_input() {
    let mut scratch = [0.0; 8];
    let encoded = InboundProducer::ring_input(
        &mut scratch,
        &[1.0, 2.0, 3.0, -4.0, 8.0, 16.0, f32::MAX, f32::NAN],
    )
    .unwrap();
    assert_eq!(encoded[0..2], [0.125, 0.25]);
    assert!(0.25 < encoded[2] && encoded[2] < -encoded[3]);
    assert_eq!(encoded[3..6], [-0.375, 0.4375, 0.46875]);
    assert!(encoded[5] < encoded[6] && encoded[6] <= 0.5);
    assert_eq!(encoded[7], 0.0);
}

#[test]
fn one_frame_bulk_render_does_not_apply_the_scalar_knee() {
    let (mut producer, mut reader) = InboundRing::open(48_000, InboundPolicy::Peer).unwrap();
    let (mut reference_producer, mut reference) =
        InboundRing::open(48_000, InboundPolicy::Peer).unwrap();
    for source in [&mut producer, &mut reference_producer] {
        for block in 0..6 {
            assert_eq!(
                source.write_tagged(&[0.99; 960], 1, block * 960, &[]),
                Ok(960)
            );
        }
    }
    let mut priming = [0.0; 960];
    assert_eq!(
        reader.render(&mut priming).unwrap(),
        reference.render(&mut priming).unwrap(),
    );
    let mut single = [0.0; 1];
    let mut pair = [0.0; 2];
    assert_eq!(reader.render(&mut single), Ok(1));
    assert_eq!(reference.render(&mut pair), Ok(2));
    assert!(pair[0] > 0.98, "the reference must exercise the knee");
    assert_eq!(single[0].to_bits(), pair[0].to_bits());
}

#[test]
fn scalar_delivery_retains_distinct_rising_peaks_on_both_polarities() {
    let (_, mut reader) = InboundRing::open(48_000, InboundPolicy::Peer).unwrap();
    let mut previous = 0.0;
    for magnitude in [
        0.25, 0.60, 0.90, 0.95, 0.99, 1.0, 1.10, 1.35, 1.75, 2.0, 4.0,
    ] {
        let positive = reader.finish_scalar(magnitude / RING_HEADROOM);
        let negative = reader.finish_scalar(-magnitude / RING_HEADROOM);
        if magnitude <= 0.95 {
            assert_eq!(positive, magnitude);
        }
        assert_eq!(negative, -positive);
        assert!(previous < positive && positive <= 1.0);
        previous = positive;
    }
}

#[test]
fn producer_headroom_preserves_float_input_and_retries_original_pcm() {
    thread_local! { static FIRST: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) }; }
    unsafe extern "C" fn accept_one(
        _: *mut ffi::rpcr3_ring,
        pcm: *const f32,
        count: u64,
        accepted: *mut u64,
    ) -> i32 {
        // The fixture always offers at least one readable sample.
        FIRST.set(unsafe { *pcm });
        unsafe {
            *accepted = count.min(1);
        }
        0
    }

    unsafe extern "C" fn accept_tagged(
        ring: *mut ffi::rpcr3_ring,
        pcm: *const f32,
        count: u64,
        _: u64,
        _: u64,
        _: *const MuteSpan,
        _: u32,
        accepted: *mut u64,
    ) -> i32 {
        unsafe { accept_one(ring, pcm, count, accepted) }
    }

    for (policy, rate) in [
        (InboundPolicy::Peer, 8_000),
        (InboundPolicy::Peer, 16_000),
        (InboundPolicy::Peer, 48_000),
        (InboundPolicy::Echo, 8_000),
        (InboundPolicy::Phone, 8_000),
        (
            InboundPolicy::Local {
                squelch_delay_ms: 0,
            },
            48_000,
        ),
        (InboundPolicy::Media, 44_100),
    ] {
        // The ring copies this table and retains the original create/destroy pair.
        let mut api = unsafe { *ffi::rpcr3_descriptor() };
        api.ring_producer_push = Some(accept_one);
        api.ring_producer_push_tagged = Some(accept_tagged);
        let (mut producer, _consumer) =
            unsafe { InboundRing::from_descriptor(rate, policy, &api) }.unwrap();
        let pcm = [2.0, 0.5, 8.0, -1.25, -8.0, -0.625, f32::NAN, f32::INFINITY];
        let encoded_pcm: [f32; 8] = [0.25, 0.0625, 0.4375, -0.15625, -0.4375, -0.078125, 0.0, 0.0];
        for tagged in [false, true] {
            for i in 0..pcm.len() {
                let accepted = if tagged {
                    producer.write_tagged(&pcm[i..], 3, i as u64, &[])
                } else {
                    producer.write(&pcm[i..])
                };
                assert_eq!(accepted, Ok(1));
                assert_eq!(FIRST.get().to_bits(), encoded_pcm[i].to_bits());
            }
        }
    }
}

#[test]
fn admitted_tail_rejects_non_original_provenance_even_with_a_native_real_count() {
    let original = ffi::RPCR3_TIMED_REAL | ffi::RPCR3_TIMED_POSITION_VALID;
    for reason in [
        ffi::RPCR3_TIMED_GAP,
        ffi::RPCR3_TIMED_PLC,
        ffi::RPCR3_TIMED_ZERO_EXTENSION,
    ] {
        let (mut writer, mut reader) = progress_timing_endpoints(original | reason, 1);
        assert_eq!(writer.write_tagged(&[0.25; 2], 1, 0, &[]), Ok(2));
        writer.finish().unwrap();
        let mut pcm = [1.0; 2];
        assert_eq!(reader.render_admitted_tail(&mut pcm), Some(1));
        assert_eq!(reader.test_timed_native_real_count(), 2);
        assert_eq!(pcm[0], 0.0);
        assert!(pcm[1] > 0.1);
    }
}

pub(crate) fn failed_peer_finish_endpoints(
    reject_token: bool,
) -> (InboundProducer, InboundConsumer) {
    // SAFETY: retain real 48 kHz Peer ownership and PCM; change only the
    // released descriptor's finish or receipt error for this receiver.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        if reject_token {
            PUSH_SCRIPT.with(|mode| mode.set(0));
            api.ring_producer_finish = Some(rejected_finish);
        } else {
            PUSH_SCRIPT.with(|mode| mode.set(3));
            api.ring_finish_status = Some(scripted_finish_status);
        }
        InboundRing::from_descriptor(48000, InboundPolicy::Peer, Box::leak(Box::new(api))).unwrap()
    }
}

#[test]
fn saturated_counted_loss_releases_live_link_without_a_new_key() {
    for rate in [8000, 48000] {
        let (mut producer, mut reader) = InboundRing::open(rate, InboundPolicy::Peer).unwrap();
        let packet = u64::from(rate / 50);
        let pcm = vec![0.25; packet as usize];
        // A negative pre-stall marker cannot satisfy the positive recovery check.
        let before = vec![-0.25; pcm.len()];
        let mut block = [0.; 960];
        for _ in 0..14 {
            assert_eq!(producer.write(&before).unwrap(), before.len());
        }
        assert!(PeerInput::render(&mut reader, &mut block).unwrap() > 0);
        // A playback interruption leaves a full queue followed by a loss span.
        // The gateway holds the successor for 200 ms. Every time it expires,
        // the new source position includes ALL the intervening 20 ms frames.
        let mut debt = reader.observe().unwrap().capacity_samples + 2 * packet;
        let mut queued_age = 0;
        let mut expired = 0;
        let mut next = 0;
        let mut played = 0;
        let mut delivered = 0;
        let mut consecutive_live = 0;
        for _ in 0..200 {
            while debt != 0 {
                let chunk = debt.min(4096);
                let accepted = producer.gap(chunk).unwrap();
                debt -= accepted;
                if accepted < chunk {
                    break;
                }
            }
            if debt == 0 {
                let prefix = producer.write(&pcm[next..]).unwrap();
                next += prefix;
                delivered += prefix;
                if next == pcm.len() {
                    next = 0;
                    queued_age = 0;
                }
            }
            let real = PeerInput::render(&mut reader, &mut block).unwrap();
            played += real;
            if real == 960 && block[192..].iter().all(|sample| *sample > 0.1) {
                consecutive_live += 1;
                if consecutive_live == 10 {
                    break;
                }
            } else {
                consecutive_live = 0;
            }
            if debt != 0 {
                queued_age += 1;
                if queued_age == 10 {
                    expired += 1;
                    queued_age = 0;
                    debt += 10 * packet;
                }
            }
        }
        assert!(expired > 0, "deadline pressure missing at {rate} Hz");
        assert!(delivered >= pcm.len() * 10);
        assert!(played >= 9600, "no live output at {rate} Hz");
        assert_eq!(consecutive_live, 10, "loss debt did not clear at {rate} Hz");
        assert!(!producer.signals().radio_keyed());
    }
}

unsafe extern "C" fn prefix_then_fail(
    _: *mut ffi::rpcr3_ring,
    output: *mut f32,
    _: u64,
    count: *mut u64,
) -> i32 {
    // SAFETY: failure fixture owns one positive read and its count destination.
    unsafe {
        *output = 0.25 / RING_HEADROOM;
        *count = 1;
    }
    -1
}

unsafe extern "C" fn reject_prefix(
    _: *mut ffi::rpcr3_ring,
    _: *mut f32,
    _: u64,
    _: *mut u64,
) -> i32 {
    -1
}

#[test]
fn older_timed_provider_preserves_receiver_capabilities_but_cannot_play_finite_blocks() {
    unsafe extern "C" fn overreport(
        _: *mut ffi::rpcr3_ring,
        _: *mut f32,
        requested: u64,
        written: *mut u64,
    ) -> i32 {
        // SAFETY: the caller has supplied a writable result slot.
        unsafe { *written = requested + 1 };
        0
    }

    // SAFETY: all untouched operations are the original process-lifetime callbacks.
    unsafe {
        let mut api = *ffi::rpcr3_descriptor();
        api.struct_size =
            std::mem::offset_of!(ffi::rpcr3_descriptor, ring_consumer_render_prefix) as u32;
        let table = Box::leak(Box::new(api));
        let copy = checked_descriptor(table).unwrap();
        assert!(copy.ring_consumer_render_sample_timed.is_some());
        assert!(copy.ring_consumer_render_prefix.is_none());
        assert!(InboundRing::from_descriptor(48000, InboundPolicy::Media, table).is_err());
        api.struct_size = std::mem::size_of_val(&api) as u32;
        api.ring_consumer_render_prefix = Some(overreport);
        let table = Box::leak(Box::new(api));
        let (_, mut reader) =
            InboundRing::from_descriptor(48000, InboundPolicy::Media, table).unwrap();
        assert_eq!(reader.render_media_prefix(&mut [0.0; 1]), (0, true));
    }
}

pub(crate) fn chunked_reader() -> (InboundConsumer, &'static std::sync::atomic::AtomicUsize) {
    use std::sync::atomic::AtomicUsize;

    static READ: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn chunks(
        _: *mut ffi::rpcr3_ring,
        output: *mut f32,
        requested: u64,
        written: *mut u64,
    ) -> i32 {
        let index = READ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (expected, count, value) = match index {
            0 => (960, 960, 0.1),
            1 => (960, 81, 0.2),
            2 => (879, 479, 0.3),
            3 => (400, 400, 0.4),
            4 => (19, 5, 0.5),
            5 => (14, 0, 0.0),
            _ => (14, 14, 0.6),
        };
        if requested != expected {
            return -1;
        }
        // SAFETY: the callback is supplied the requested writable slice and count slot.
        unsafe {
            let block = std::slice::from_raw_parts_mut(output, count);
            block.fill(value / crate::link::ring::RING_HEADROOM);
            *written = count as u64;
        }
        0
    }

    // SAFETY: the immutable table is copied for this reader alone and retained for its lifetime.
    let mut api = unsafe { *ffi::rpcr3_descriptor() };
    api.ring_consumer_render_prefix = Some(chunks);
    // SAFETY: the supplied descriptor and native callbacks remain live for the whole test.
    let (_producer, consumer) = unsafe {
        InboundRing::from_descriptor(48000, InboundPolicy::Media, Box::leak(Box::new(api)))
    }
    .unwrap();
    (consumer, &READ)
}

#[test]
fn late_pcm_cancels_startup_drain_and_protects_the_recovery_reserve() {
    let (mut writer, mut reader) = InboundRing::open(48000, InboundPolicy::Peer).unwrap();
    let mut audio = [0.0; 960];
    let mut remaining = reader.observe().unwrap().capacity_samples;
    while remaining != 0 {
        let offered = remaining.min(4096);
        assert_eq!(writer.gap(offered), Ok(offered));
        remaining -= offered;
    }
    assert_eq!(writer.gap(1), Ok(0));
    // The provider may count initial filter history as real. Admission still
    // requires an actual producer publication before draining any extra PCM.
    assert_eq!(writer.signals().pcm_epoch(), 0);
    assert_eq!(reader.clock_idle_loss(&mut audio), Ok(0));
    reader.render(&mut audio).unwrap();
    assert_eq!(reader.clock_idle_loss(&mut audio[..7]), Ok(0));

    // The controller chose silence before publication. The producer publishes
    // live PCM before that silent turn enters the reader. Leave it queued.
    assert_eq!(writer.write(&[0.25; 160]), Ok(160));
    let queued = reader.observe().unwrap().available_samples;
    PeerInput::silence(&mut reader, &mut audio);
    assert_eq!(reader.observe().unwrap().available_samples, queued);

    // The normal availability clock owns the entire reserve after a fence.
    writer.signals().prepare_asl_receive_fence();
    writer.signals().set_asl_receive_fenced(true);
    assert_eq!(reader.clock_idle_loss(&mut audio), Ok(0));
    assert_eq!(reader.observe().unwrap().available_samples, queued);
}

#[test]
fn idle_loss_recovery_cannot_borrow_from_the_target_reserve() {
    let (mut writer, mut reader) = InboundRing::open(48000, InboundPolicy::Peer).unwrap();
    let mut audio = [0.0; 960];
    // Cross the priming threshold before simulating the missing packets.
    for _ in 0..6 {
        assert_eq!(writer.write(&[0.25; 960]), Ok(960));
    }
    assert_eq!(writer.gap(4096), Ok(4096));
    assert_eq!(writer.gap(4096), Ok(4096));
    for _ in 0..12 {
        reader.render(&mut audio).unwrap();
    }
    let state = reader.observe().unwrap();
    assert!(state.consecutive_shortfall_samples >= 2880);
    assert!(state.available_samples <= state.target_samples);
    assert_eq!(reader.clock_idle_loss(&mut audio), Ok(0));
    let after = reader.observe().unwrap();
    assert_eq!(after.available_samples, state.available_samples);
    assert_eq!(
        after.consecutive_shortfall_samples,
        state.consecutive_shortfall_samples
    );
}

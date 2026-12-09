use super::*;

struct SequenceTestReader {
    samples: Vec<f32>,
    offset: usize,
    fail: bool,
    cancelled: bool,
}

impl PcmStreamReader for SequenceTestReader {
    fn render(&mut self, output: &mut [f32]) -> PcmRead {
        if self.fail {
            return PcmRead::Failed;
        }
        if self.offset == self.samples.len() {
            return PcmRead::Finished;
        }
        let count = output.len().min(self.samples.len() - self.offset);
        output[..count].copy_from_slice(&self.samples[self.offset..self.offset + count]);
        self.offset += count;
        PcmRead::Samples(count)
    }

    fn cancel(&mut self) {
        self.cancelled = true;
    }
}

fn sequence_reader(samples: &[f32], fail: bool) -> Box<dyn PcmStreamReader> {
    Box::new(SequenceTestReader {
        samples: samples.to_vec(),
        offset: 0,
        fail,
        cancelled: false,
    })
}

struct PendingOnceReader {
    pending: bool,
    samples: Vec<f32>,
    offset: usize,
}

struct ZeroThenFinishedReader(bool);

impl PcmStreamReader for ZeroThenFinishedReader {
    fn render(&mut self, _: &mut [f32]) -> PcmRead {
        if std::mem::replace(&mut self.0, false) {
            PcmRead::FinalSamples(0)
        } else {
            PcmRead::Finished
        }
    }
}

impl PcmStreamReader for PendingOnceReader {
    fn render(&mut self, output: &mut [f32]) -> PcmRead {
        if self.pending {
            self.pending = false;
            return PcmRead::Pending;
        }
        if self.offset == self.samples.len() {
            return PcmRead::Finished;
        }
        let count = output.len().min(self.samples.len() - self.offset);
        output[..count].copy_from_slice(&self.samples[self.offset..self.offset + count]);
        self.offset += count;
        PcmRead::Samples(count)
    }
}

fn parrot_media(samples: &[f32]) -> PreparedMedia {
    PreparedMedia::new_parrot_stream(None, sequence_reader(samples, false))
}

#[test]
fn prepared_status_queue_rejects_the_fifth_item() {
    let settings = MorseSettings::default();
    let (_, mut control, _) = TelemetryPlanner::new(settings, -6);
    for _ in 0..4 {
        assert!(
            control.queue_prepared_status(
                PreparedMedia::new(Some(vec![0.25]), "E", settings).unwrap()
            )
        );
    }
    assert!(!control.can_queue_status());
    assert!(
        !control
            .queue_prepared_status(PreparedMedia::new(Some(vec![0.25]), "E", settings).unwrap())
    );
}

#[test]
fn prepared_status_queue_rejects_a_full_ring_without_incrementing_outstanding() {
    let settings = MorseSettings::default();
    let (_, mut control, _) = TelemetryPlanner::new(settings, -6);
    for _ in 0..4 {
        control
            .pending
            .push(PreparedMedia::new(Some(vec![0.25]), "E", settings).unwrap())
            .unwrap();
    }

    assert!(
        !control.queue_prepared_status(PreparedMedia::new(Some(vec![0.5]), "T", settings).unwrap())
    );
    assert_eq!(control.outstanding, 0);
}

#[test]
fn test_pcm_stream_reports_partial_and_finished_reads_and_restarts_fallback() {
    let mut stream = TestPcmStream {
        primary: vec![0.25, 0.5],
        fallback: vec![0.75],
        offset: 0,
        use_fallback: false,
    };
    let mut output = [0.0; 1];
    assert_eq!(stream.render(&mut output), PcmRead::Samples(1));
    assert_eq!(output[0], 0.25);
    assert_eq!(
        stream.select_morse_fallback(),
        crate::audio::MorseSwitch::Selected
    );
    assert_eq!(stream.render(&mut output), PcmRead::FinalSamples(1));
    assert_eq!(output[0], 0.75);
    assert_eq!(stream.render(&mut output), PcmRead::Finished);
    stream.start();
    assert_eq!(stream.render(&mut []), PcmRead::Finished);
}

#[test]
fn parrot_sequence_plays_report_then_recording() {
    let mut sequence = ParrotSequence::new(
        Some(sequence_reader(&[0.1, 0.2], false)),
        sequence_reader(&[0.7, 0.8], false),
    );
    sequence.start();
    let mut output = [0.0; 2];
    assert_eq!(sequence.render(&mut output), PcmRead::Samples(2));
    assert_eq!(output, [0.1, 0.2]);
    assert_eq!(sequence.render(&mut output), PcmRead::Samples(2));
    assert_eq!(output, [0.7, 0.8]);
    assert_eq!(sequence.render(&mut output), PcmRead::Finished);
}

#[test]
fn parrot_sequence_skips_failed_speech_and_plays_recording() {
    let mut sequence = ParrotSequence::new(
        Some(sequence_reader(&[], true)),
        sequence_reader(&[0.6], false),
    );
    sequence.start();
    let mut output = [0.0; 1];
    assert_eq!(sequence.render(&mut output), PcmRead::Samples(1));
    assert_eq!(output, [0.6]);
}

#[test]
fn parrot_sequence_skips_zero_length_final_report_and_starts_recording() {
    let mut sequence = ParrotSequence::new(
        Some(Box::new(ZeroThenFinishedReader(true))),
        sequence_reader(&[0.6], false),
    );
    sequence.start();
    let mut output = [0.0; 1];

    assert_eq!(sequence.render(&mut output), PcmRead::Samples(1));
    assert_eq!(output, [0.6]);
}

#[test]
fn parrot_sequence_waits_for_pending_report_then_cancels_both_streams() {
    let mut sequence = ParrotSequence::new(
        Some(Box::new(PendingOnceReader {
            pending: true,
            samples: vec![0.1],
            offset: 0,
        })),
        sequence_reader(&[0.8], false),
    );
    sequence.start();
    let mut output = [0.0; 1];
    assert_eq!(sequence.render(&mut []), PcmRead::Pending);
    assert_eq!(sequence.render(&mut output), PcmRead::Pending);
    assert_eq!(sequence.render(&mut output), PcmRead::Samples(1));
    assert_eq!(output, [0.1]);
    assert_eq!(sequence.render(&mut output), PcmRead::Samples(1));
    assert_eq!(output, [0.8]);
    sequence.cancel();
}

#[test]
fn parrot_lifecycle_acknowledges_enable_and_preserves_disable_request_on_full_queue() {
    let (_, mut control, _) = TelemetryPlanner::new(MorseSettings::default(), -6);
    assert!(control.set_parrot_enabled(false));
    assert!(!control.set_parrot_enabled(true));

    let (requests, mut audio_requests) = RingBuffer::new(1);
    let (mut audio_acknowledgements, acknowledgements) = RingBuffer::new(1);
    let flag = Arc::new(AtomicBool::new(false));
    control.configure_parrot_lifecycle(requests, acknowledgements, Arc::clone(&flag));
    assert!(control.set_parrot_enabled(true));
    assert!(flag.load(Ordering::Acquire));
    assert!(!control.set_parrot_enabled(false));
    let ParrotRequest::Enable(capture) = audio_requests.pop().unwrap() else {
        panic!("enable request queued");
    };
    audio_acknowledgements.push(ParrotAck::Enabled).unwrap();
    control.reclaim_parrot_lifecycle();
    assert!(control.parrot.is_some());
    assert!(control.set_parrot_enabled(false));
    assert!(!control.parrot_enabled());
    assert!(!flag.load(Ordering::Acquire));
    assert!(matches!(
        audio_requests.pop().unwrap(),
        ParrotRequest::Disable
    ));
    audio_acknowledgements
        .push(ParrotAck::Disabled(capture))
        .unwrap();
    control.reclaim_parrot_lifecycle();
    assert!(control.parrot.is_none());
}

#[test]
fn parrot_enable_queue_full_does_not_change_state() {
    let (_, mut control, _) = TelemetryPlanner::new(MorseSettings::default(), -6);
    let (mut requests, _) = RingBuffer::new(1);
    let (_, acknowledgements) = RingBuffer::new(1);
    let flag = Arc::new(AtomicBool::new(false));
    requests.push(ParrotRequest::Disable).unwrap();
    control.configure_parrot_lifecycle(requests, acknowledgements, Arc::clone(&flag));

    assert!(!control.set_parrot_enabled(true));
    assert!(!control.parrot_enabled());
    assert!(!flag.load(Ordering::Acquire));
}

#[test]
fn parrot_disable_queue_full_does_not_change_state() {
    let (_, mut control, _) = TelemetryPlanner::new(MorseSettings::default(), -6);
    let (mut requests, _) = RingBuffer::new(1);
    let (_, acknowledgements) = RingBuffer::new(1);
    let flag = Arc::new(AtomicBool::new(true));
    requests.push(ParrotRequest::Disable).unwrap();
    control.parrot_enabled = true;
    control.configure_parrot_lifecycle(requests, acknowledgements, Arc::clone(&flag));

    assert!(!control.set_parrot_enabled(false));
    assert!(control.parrot_enabled());
    assert!(flag.load(Ordering::Acquire));
}

#[test]
fn parrot_queue_rejects_status_and_resets_busy_after_full_ring() {
    let (_, mut control, _) = TelemetryPlanner::new(MorseSettings::default(), -6);
    assert!(!control.queue_prepared_parrot(parrot_media(&[0.4])));
    control.parrot_enabled = true;
    assert!(!control.queue_prepared_parrot(
        PreparedMedia::new(Some(vec![0.5]), "E", MorseSettings::default()).unwrap()
    ));
    assert!(
        control
            .parrot_pending
            .push(super::QueuedParrot {
                media: parrot_media(&[0.6]),
                epoch: 0
            })
            .is_ok()
    );

    assert!(!control.queue_prepared_parrot(parrot_media(&[0.7])));
    assert!(!control.parrot_busy.load(Ordering::Acquire));
}

#[test]
fn parrot_queue_holds_one_item_until_callback_reclaims_it() {
    let (mut planner, mut control, _) = TelemetryPlanner::new(MorseSettings::default(), -6);
    control.parrot_enabled = true;
    assert!(control.queue_prepared_parrot(parrot_media(&[0.4])));
    assert!(!control.queue_prepared_parrot(parrot_media(&[0.5])));
    planner.start_parrot(0);
    assert!(planner.active == Some(Source::Parrot));
    assert!(planner.parrot.is_some());
    planner.finish_parrot();
    assert!(planner.active.is_none());
    assert!(planner.parrot.is_none());
    assert!(!control.queue_prepared_parrot(parrot_media(&[0.5])));
    control.reclaim().for_each(drop);
    assert!(control.queue_prepared_parrot(parrot_media(&[0.5])));
}

#[test]
fn parrot_queue_retires_a_capture_from_the_previous_isolation_epoch() {
    let (mut planner, mut control, _) = TelemetryPlanner::new(MorseSettings::default(), -6);
    control.parrot_enabled = true;
    assert!(control.queue_prepared_parrot(parrot_media(&[0.4])));

    // An admission racing the audio owner's epoch transition can reach the queue late.
    planner.parrot_epoch.store(2, Ordering::Release);
    planner.start_parrot(1);
    assert!(planner.active.is_none());
    assert!(planner.parrot.is_none());
    let queued = control.take_telemetry_observation().unwrap();
    let cancelled = control.take_telemetry_observation().unwrap();
    assert_eq!(queued.phase, TelemetryPhase::Queued);
    assert_eq!(cancelled.phase, TelemetryPhase::Cancelled);
    assert_eq!(cancelled.id, queued.id);
    assert_eq!(cancelled.reason, Some("parrot_interrupted"));
    assert!(control.take_telemetry_observation().is_none());
    assert_eq!(control.reclaim().count(), 1);

    assert!(control.queue_prepared_parrot(parrot_media(&[0.5])));
    planner.start_parrot(2);
    assert!(planner.parrot.is_some());
}

#[test]
fn empty_parrot_planner_and_unconfigured_capture_recycle_are_noops() {
    let (_, mut control, _) = TelemetryPlanner::new(MorseSettings::default(), -6);
    let (mut recorder, mut capture_control) = ParrotCapture::new();
    recorder.observe(true, &[0.25]);
    recorder.observe(false, &[]);
    control.recycle_parrot_capture(capture_control.take_completed().unwrap());

    let (mut planner, _, _) = TelemetryPlanner::new(MorseSettings::default(), -6);
    planner.start_parrot(0);
    planner.finish_parrot();
    assert!(planner.parrot.is_none());
}

#[test]
fn telemetry_observations_distinguish_queued_audio_from_pcm_and_terminal_results() {
    use super::super::{ControllerSettings, CourtesySettings, NodeController};
    use crate::controller::TelemetryPhase;

    let (mut node, mut control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    assert!(
        control.queue_prepared_status(
            PreparedMedia::new_stream(sequence_reader(&[0.2], false)).unwrap()
        )
    );
    let mut rx = [0.0; 48];
    node.process_audio(true, false, &[], &mut rx);
    let queued = control.take_telemetry_observation().unwrap();
    assert_eq!(queued.phase, TelemetryPhase::Queued);
    assert!(control.take_telemetry_observation().is_none());

    let mut quiet = [0.0; 12_480];
    node.process_audio(false, false, &[], &mut quiet);
    let started = control.take_telemetry_observation().unwrap();
    assert_eq!(started.phase, TelemetryPhase::Started);
    assert_eq!(started.id, queued.id);
    assert!(started.sample_position > queued.sample_position);
    let finished = control.take_telemetry_observation().unwrap();
    assert_eq!(finished.phase, TelemetryPhase::Finished);
    assert_eq!(finished.id, queued.id);

    assert!(
        control
            .queue_prepared_status(PreparedMedia::new_stream(sequence_reader(&[], true)).unwrap())
    );
    node.process_audio(false, false, &[], &mut quiet);
    let queued = control.take_telemetry_observation().unwrap();
    let failed = control.take_telemetry_observation().unwrap();
    assert_eq!(queued.phase, TelemetryPhase::Queued);
    assert_eq!(failed.phase, TelemetryPhase::Failed);
    assert_eq!(failed.id, queued.id);
    assert!(control.take_telemetry_observation().is_none());
}

#[test]
fn courtesy_observation_retires_its_own_queued_instance_before_pcm() {
    use super::super::{ControllerSettings, CourtesySettings, NodeController, TelemetryPhase};

    let courtesy = CourtesySettings {
        link: Some(PreparedMedia::new_stream(sequence_reader(&[0.1], false)).unwrap()),
        ..CourtesySettings::default()
    };
    let (mut node, mut control) = NodeController::new(
        ControllerSettings {
            courtesy_delay_ms: 250,
            ..ControllerSettings::default()
        },
        vec![],
        vec![],
        courtesy,
    )
    .unwrap();
    node.link_unkeyed("2000", "", false);
    let queued = control.take_telemetry_observation().unwrap();
    assert_eq!(queued.phase, TelemetryPhase::Queued);
    assert_eq!(queued.category, "courtesy");
    assert_eq!(queued.deadline_sample, Some(12_000));
    node.link_keyed("3000");
    assert!(control.take_telemetry_observation().is_none());
    node.link_keyed("2000");
    let cancelled = control.take_telemetry_observation().unwrap();
    assert_eq!(cancelled.phase, TelemetryPhase::Cancelled);
    assert_eq!(cancelled.id, queued.id);
    assert_eq!(cancelled.reason, Some("source_rekeyed"));
    assert!(control.take_telemetry_observation().is_none());
}

#[test]
fn polite_id_observation_retains_its_deadline_without_a_pcm_start() {
    use super::super::{
        ControllerSettings, CourtesySettings, Identifier, NodeController, TelemetryPhase,
    };

    let identifier = Identifier {
        media: PreparedMedia::new_stream(sequence_reader(&[0.2], false)).unwrap(),
        interval_ms: 10,
        priority: 1,
        first_key_only: false,
        regardless_of_activity: true,
        polite_maximum_wait_ms: Some(300),
    };
    let (mut node, mut control) = NodeController::new(
        ControllerSettings {
            full_duplex: true,
            ..ControllerSettings::default()
        },
        vec![identifier],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let mut traffic = [0.125; 960];
    node.process_audio(true, false, &[], &mut traffic);
    let queued = control.take_telemetry_observation().unwrap();
    assert_eq!(queued.category, "id");
    assert_eq!(queued.phase, TelemetryPhase::Queued);
    assert_eq!(queued.deadline_sample, Some(14_880));
    assert!(control.take_telemetry_observation().is_none());
}

#[test]
fn pending_command_replies_stop_keying_when_superseded_or_past_the_polite_deadline() {
    use super::super::TelemetryPhase;

    let (mut planner, mut control, _) = TelemetryPlanner::new(MorseSettings::default(), -6);
    let response = || {
        PreparedMedia::new_stream(sequence_reader(&[0.25], false))
            .unwrap()
            .with_command_response()
    };
    let superseded = Arc::new(AtomicBool::new(false));
    assert!(control.queue_prepared_status(response().with_delivery(
        48,
        PoliteDelivery {
            maximum_wait_ms: 1,
            ..Default::default()
        }
    )));
    assert!(control.queue_prepared_status(response().cancel_when(Arc::clone(&superseded))));
    planner.poll_status(0);
    planner.expire_status(0, true, false, false, None, false);
    assert!(planner.status_keys_before_audio(0));
    let first = control.take_telemetry_observation().unwrap();
    let second = control.take_telemetry_observation().unwrap();
    assert_eq!(
        (first.phase, second.phase),
        (TelemetryPhase::Queued, TelemetryPhase::Queued)
    );

    superseded.store(true, Ordering::Release);
    planner.expire_status(47, true, false, false, None, false);
    assert!(planner.status_keys_before_audio(47));
    planner.expire_status(48, true, false, false, None, false);
    assert!(!planner.status_keys_before_audio(48));
    planner.poll_status(48);
    for (id, reason) in [(first.id, "polite_deadline"), (second.id, "cancelled")] {
        let retired = control.take_telemetry_observation().unwrap();
        assert_eq!(
            (retired.id, retired.phase, retired.reason),
            (id, TelemetryPhase::Cancelled, Some(reason))
        );
    }
    assert!(control.take_telemetry_observation().is_none());
    assert_eq!(control.reclaim().count(), 2);
}

#[test]
fn a_new_transmission_cancels_the_queued_link_reply_without_losing_other_audio() {
    use super::super::{ControllerSettings, CourtesySettings, NodeController, TelemetryPhase};

    for linked in [false, true] {
        let (mut node, mut control) = NodeController::new(
            ControllerSettings::default(),
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();
        let message =
            |sample| PreparedMedia::new_stream(sequence_reader(&[sample], false)).unwrap();
        assert!(control.queue_prepared_status(message(0.125)));
        assert!(control.queue_prepared_status(message(0.5).with_terminal_link_response(0)));
        assert!(control.queue_prepared_status(message(0.25)));

        let mut occupied = [0.0; 48];
        node.process_audio(!linked, linked, &[], &mut occupied);
        assert_eq!(occupied, [0.0; 48]);
        let [first, confirmation, last] = std::array::from_fn(|_| {
            let observation = control.take_telemetry_observation().unwrap();
            assert_eq!(observation.phase, TelemetryPhase::Queued);
            observation.id
        });
        assert!(control.take_telemetry_observation().is_none());

        let mut after_release = vec![0.0; super::super::samples(300) as usize];
        node.process_audio(false, false, &[], &mut after_release);
        let audible: Vec<_> = after_release
            .into_iter()
            .filter(|&sample| sample != 0.0)
            .collect();
        assert_eq!(audible, [0.125, 0.25]);

        let observations: Vec<_> = std::iter::from_fn(|| control.take_telemetry_observation())
            .map(|observation| (observation.id, observation.phase, observation.reason))
            .collect();
        assert_eq!(
            observations,
            [
                (first, TelemetryPhase::Started, None),
                (first, TelemetryPhase::Finished, None),
                (confirmation, TelemetryPhase::Cancelled, Some("cancelled")),
                (last, TelemetryPhase::Started, None),
                (last, TelemetryPhase::Finished, None)
            ]
        );
        assert_eq!(control.reclaim().count(), 3);
    }
}

#[test]
fn display_copy_is_bounded_and_only_observed_at_public_pcm_start() {
    use super::super::{ControllerSettings, CourtesySettings, NodeController, TelemetryPhase};

    let (mut node, mut control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    let text = format!("Connected from {}secret", "界".repeat(100));
    let media = PreparedMedia::new_stream(sequence_reader(&[0.2], false))
        .unwrap()
        .with_display_text(&text);
    assert!(control.queue_prepared_status(media));
    let mut audio = [0.0; 12_480];
    node.process_audio(false, false, &[], &mut audio);
    let queued = control.take_telemetry_observation().unwrap();
    let started = control.take_telemetry_observation().unwrap();
    let finished = control.take_telemetry_observation().unwrap();
    assert_eq!(queued.display_text(), None);
    assert_eq!(started.phase, TelemetryPhase::Started);
    let display = started.display_text().unwrap();
    assert!(display.starts_with("Connected from 界"));
    assert_eq!(display.len(), 159);
    assert!(!display.contains("secret"));
    assert_eq!(finished.display_text(), None);

    let unlabeled = PreparedMedia::new_stream(sequence_reader(&[0.2], false))
        .unwrap()
        .with_display_text(std::hint::black_box(" \n\t"));
    assert!(control.queue_prepared_status(unlabeled));
    node.process_audio(false, false, &[], &mut audio);
    let queued = control.take_telemetry_observation().unwrap();
    let started = control.take_telemetry_observation().unwrap();
    let finished = control.take_telemetry_observation().unwrap();
    assert_eq!(queued.phase, TelemetryPhase::Queued);
    assert_eq!(started.phase, TelemetryPhase::Started);
    assert_eq!(started.display_text(), None);
    assert_eq!(finished.phase, TelemetryPhase::Finished);

    let private = PreparedMedia::new_stream(sequence_reader(&[0.2], false))
        .unwrap()
        .with_display_text("unpublished voice menu")
        .private_telemetry()
        .with_display_text("private prompt");
    assert!(control.queue_prepared_status(private));
    node.process_audio(false, false, &[], &mut audio);
    assert!(control.take_telemetry_observation().is_none());

    let earlier = crate::link::PeerSignals::new();
    earlier.set_radio_keyed(true);
    let peer = crate::link::PeerSignals::new();
    let target = peer.reply_target();
    let reply = PreparedMedia::new_stream(sequence_reader(&[0.2], false))
        .unwrap()
        .wait_for_unkey(Some(earlier.reply_target()))
        .reply_to(Some(target.clone()))
        .with_display_text("peer reply");
    assert!(reply.private_reply());
    assert_eq!(reply.3.as_ref(), Some(&target));
    assert!(control.queue_prepared_status(reply));
    node.process_audio(false, false, &[], &mut audio);
    for phase in [
        TelemetryPhase::Queued,
        TelemetryPhase::Started,
        TelemetryPhase::Finished,
    ] {
        let observed = control.take_telemetry_observation().unwrap();
        assert_eq!(
            (observed.phase, observed.audience, observed.display_text()),
            (phase, "originating_peer", None)
        );
    }
}

#[test]
fn playback_observation_overflow_coalesces_loss_and_ignores_repeated_start() {
    use super::super::TelemetryPhase;

    let (mut trace, mut observations) = observation::channel();
    let mut ticket = trace.queue(0, "status", "local", None);
    trace.started(&mut ticket, 1, None);
    trace.started(&mut ticket, 2, None);
    assert_eq!(observations.pop().unwrap().phase, TelemetryPhase::Queued);
    assert_eq!(observations.pop().unwrap().phase, TelemetryPhase::Started);
    assert!(observations.pop().is_none());
    assert!(!observations.lost());

    for sample in 3..=132 {
        trace.queue(sample, "status", "local", None);
    }
    assert!(observations.lost());
    assert!(!observations.lost());
    let retained: Vec<_> = std::iter::from_fn(|| observations.pop()).collect();
    assert_eq!(retained.len(), 128);
    assert_eq!(retained.last().unwrap().sample_position, 130);
}

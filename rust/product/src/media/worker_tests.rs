use super::*;
use std::path::Path;
use std::sync::atomic::AtomicUsize;

fn segment(ring: InboundConsumer, budget: u64) -> SegmentConsumer {
    SegmentConsumer {
        ring,
        progress: Arc::new(SegmentProgress {
            budget: AtomicU64::new(budget),
            undrainable: AtomicBool::new(false),
        }),
        consumed: 0,
        read_failed: false,
    }
}

#[test]
fn finite_segment_stops_at_its_published_budget_until_more_source_arrives() {
    let (mut producer, consumer) = InboundRing::open(48_000, InboundPolicy::Media).unwrap();
    producer.write(&[0.25; 8]).unwrap();
    let mut consumer = segment(consumer, 0);

    assert_eq!(consumer.render_sample().unwrap(), None);
    assert_eq!(consumer.consumed, 0);
    assert!(!consumer.finished(false));

    consumer.progress.budget.store(1, Ordering::Release);
    assert!(consumer.render_sample().unwrap().is_some());
    assert_eq!(consumer.render_sample().unwrap(), None);
    assert_eq!(consumer.consumed, 1);
    assert!(!consumer.finished(false));
    drop(producer);
    assert!(consumer.finished(false));
}

static READS: AtomicUsize = AtomicUsize::new(0);
static READING: AtomicBool = AtomicBool::new(false);
static RELEASE_READ: AtomicBool = AtomicBool::new(false);

fn composition_tone(frequency: u32) -> MediaSource {
    MediaSource {
        tone: Some(rpt_advanced_core::media::ToneSource {
            sequence: format!("{frequency}/10"),
            level_db: -6,
        }),
        ..MediaSource::default()
    }
}

#[test]
fn composition_boundary_rechecks_late_generation() {
    let (mut current, current_rx) = InboundRing::open(48_000, InboundPolicy::Media).unwrap();
    current.write(&[0.25]).unwrap();
    drop(current);
    let (mut stale, stale_rx) = InboundRing::open(48_000, InboundPolicy::Media).unwrap();
    stale.write(&[0.75; 8]).unwrap();
    drop(stale);
    let (mut ready_tx, ready) = RingBuffer::new(1);
    ready_tx.push((1, 0, segment(stale_rx, 8))).unwrap();
    let (retired, _retired_rx) = RingBuffer::new(1);
    let control = Arc::new(JobControl::default());
    control.requested.store(2, Ordering::Release);
    let mut reader = StreamReader {
        control,
        ready,
        retired,
        generation: 2,
        delay_remaining: 0,
        consumer: Some((2, segment(current_rx, 1))),
        morse_available: true,
        fallback_morse_pending: false,
    };
    let mut output = [0.0; 16];
    assert_eq!(reader.render(&mut output), PcmRead::Samples(1));
    assert_eq!(&output[1..], &[0.0; 15]);
}

#[test]
fn composition_failure_preserves_pending_converter_tail() {
    let (mut producer, consumer) = InboundRing::open(48_000, InboundPolicy::Media).unwrap();
    let (_ready_tx, ready) = RingBuffer::new(1);
    let (retired, _retired_rx) = RingBuffer::new(1);
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    control.failed.store(1, Ordering::Release);
    control.completed.store(1, Ordering::Release);
    let mut reader = StreamReader {
        control,
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(consumer, 8))),
        morse_available: false,
        fallback_morse_pending: false,
    };
    // Model converter latency: a temporary empty result is not lost source PCM.
    assert_eq!(reader.render(&mut [0.0; 16]), PcmRead::Pending);
    producer.write(&[0.25; 8]).unwrap();
    drop(producer);
    assert_eq!(reader.render(&mut [0.0; 16]), PcmRead::Samples(8));
    assert_eq!(reader.render(&mut [0.0; 16]), PcmRead::Failed);
}

fn composition_morse(text: &str) -> rpt_advanced_core::media::MorseSource {
    rpt_advanced_core::media::MorseSource {
        text: text.into(),
        speed_wpm: 20,
        frequency_hz: 800.0,
        level_db: -6,
    }
}

fn composition_render(primary: Vec<MediaSource>) -> Vec<f32> {
    let file = fixture_context(fixture(22_050, 441, 0.25), true, false);
    let mut session = StationSession::new("1000".into(), 1, file, context(None)).unwrap();
    let mut reader = session
        .register_program(
            rpt_advanced_core::media::MediaProgram {
                primary,
                morse: vec![],
            },
            false,
        )
        .unwrap();
    session.start().unwrap();
    reader.start();
    collect_samples(reader.as_mut(), &mut [0.0; 97])
}

#[test]
fn composition_file_success_keeps_following_macro() {
    let file = MediaSource {
        file: Some("test.wav".into()),
        ..MediaSource::default()
    };
    let following = composition_tone(1_000);
    let mut expected = composition_render(vec![file.clone()]);
    expected.extend(composition_render(vec![following.clone()]));
    assert_eq!(composition_render(vec![file, following]), expected);
}

#[test]
fn composition_segment_rates_keep_final_samples() {
    let sources = vec![
        composition_tone(500),
        MediaSource {
            file: Some("test.wav".into()),
            ..MediaSource::default()
        },
        composition_tone(1_000),
    ];
    let expected: Vec<_> = sources
        .iter()
        .flat_map(|source| composition_render(vec![source.clone()]))
        .collect();
    assert!(expected.len() >= 1_920);
    assert_eq!(composition_render(sources), expected);
}

#[test]
fn composition_producer_waits_for_the_two_live_segment_consumers() {
    let mut session = StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    let mut reader = session
        .register_program(
            MediaProgram {
                primary: vec![
                    composition_tone(500),
                    composition_tone(750),
                    composition_tone(1_000),
                ],
                morse: vec![],
            },
            false,
        )
        .unwrap();
    let mut job = session.jobs.pop().unwrap();
    let control = Arc::clone(&job.control);
    reader.start();
    let mut task = std::pin::pin!(produce(
        &mut job,
        1,
        (&session.file, &session.speech),
        &session.stopping,
        &session.lifecycle,
        InboundRing::open,
        #[cfg(target_os = "linux")]
        None,
    ));
    let mut cx = std::task::Context::from_waker(Waker::noop());

    // Each ten-ms tone and its filter tail fit in one finite ring. Let the
    // first segment finish while the reader leaves its ready slot full.
    for _ in 0..32 {
        assert!(task.as_mut().poll(&mut cx).is_pending());
    }
    assert_eq!(control.consumer_outstanding.load(Ordering::Acquire), 1);
    assert_eq!(control.completed.load(Ordering::Acquire), 0);
    assert_eq!(control.failed.load(Ordering::Acquire), 0);

    // Acquire one sample, freeing the ready slot while retaining its consumer.
    assert_eq!(reader.render(&mut [0.0; 1]), PcmRead::Samples(1));
    for _ in 0..32 {
        assert!(task.as_mut().poll(&mut cx).is_pending());
    }
    assert_eq!(control.consumer_outstanding.load(Ordering::Acquire), 2);
    assert_eq!(control.completed.load(Ordering::Acquire), 0);
    assert_eq!(control.failed.load(Ordering::Acquire), 0);

    let mut samples = 1;
    for _ in 0..128 {
        if task.as_mut().poll(&mut cx).is_ready() {
            assert_eq!(reader.render(&mut [0.0; 1]), PcmRead::Finished);
            assert_eq!(samples, 1_440);
            assert_eq!(control.completed.load(Ordering::Acquire), 1);
            assert_eq!(control.consumer_outstanding.load(Ordering::Acquire), 0);
            return;
        }
        match reader.render(&mut [0.0; 64]) {
            PcmRead::Samples(count) | PcmRead::FinalSamples(count) => samples += count,
            PcmRead::Finished | PcmRead::Pending => {}
            PcmRead::Failed => panic!("composed media failed after backpressure"),
        }
    }
    panic!("composed media did not finish after resuming the reader");
}

#[test]
fn composition_fractional_source_duration_excludes_flush_guard() {
    for count in [1, 8, 440, 442] {
        let file = fixture_context(fixture(22_050, count, 0.25), true, false);
        let mut session = StationSession::new("1000".into(), 1, file, context(None)).unwrap();
        let mut reader = session
            .register(MediaSource {
                file: Some("test.wav".into()),
                ..MediaSource::default()
            })
            .unwrap();
        session.start().unwrap();
        reader.start();
        assert_eq!(
            collect_samples(reader.as_mut(), &mut [0.0; 97]).len(),
            (count * 48_000).div_ceil(22_050),
            "source samples={count}"
        );
    }
}

#[test]
fn composition_stream_one_completion() {
    let mut session = StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    let mut reader = session
        .register_program(
            rpt_advanced_core::media::MediaProgram {
                primary: vec![
                    composition_tone(500),
                    composition_tone(1_000),
                    composition_tone(1_500),
                ],
                morse: vec![],
            },
            false,
        )
        .unwrap();
    session.start().unwrap();
    reader.start();
    let mut count = 0;
    let mut final_samples = false;
    for _ in 0..10_000 {
        match reader.render(&mut [0.0; 31]) {
            PcmRead::Samples(n) => {
                assert!(!final_samples);
                count += n;
            }
            PcmRead::FinalSamples(n) => {
                assert!(!final_samples);
                final_samples = true;
                count += n;
            }
            PcmRead::Pending => thread::sleep(Duration::from_millis(1)),
            PcmRead::Finished => {
                assert!(count >= 1_440);
                return;
            }
            PcmRead::Failed => panic!("valid program failed"),
        }
    }
    panic!("program did not complete");
}

#[test]
fn composition_receive_restarts_full_morse() {
    let morse = vec![composition_morse("E"), composition_morse("T")];
    let expected: Vec<_> = morse
        .iter()
        .flat_map(|source| {
            composition_render(vec![MediaSource {
                morse: Some(source.clone()),
                ..MediaSource::default()
            }])
        })
        .collect();
    let mut session = StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    let mut reader = session
        .register_program(
            rpt_advanced_core::media::MediaProgram {
                primary: vec![composition_tone(500), composition_tone(1_000)],
                morse,
            },
            false,
        )
        .unwrap();
    session.start().unwrap();
    reader.start();
    let mut heard = false;
    for _ in 0..10_000 {
        if matches!(reader.render(&mut [0.0; 17]), PcmRead::Samples(_)) {
            heard = true;
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(heard);
    assert_ne!(reader.select_morse_fallback(), MorseSwitch::Unavailable);
    assert_eq!(collect_samples(reader.as_mut(), &mut [0.0; 97]), expected);
}

#[test]
fn composition_attention_positions_survive_speech_fallback() {
    let message = MediaSource {
        speech: Some(rpt_advanced_core::media::SpeechSource {
            text: "unavailable".into(),
            model: "missing.onnx".into(),
            speed_percent: 100,
            level_db: -6,
        }),
        morse: Some(composition_morse("E")),
        ..MediaSource::default()
    };
    let sources = vec![
        composition_tone(500),
        message.clone(),
        composition_tone(1_000),
        message,
        composition_tone(1_500),
    ];
    let expected: Vec<_> = sources
        .iter()
        .flat_map(|source| composition_render(vec![source.clone()]))
        .collect();
    assert_eq!(composition_render(sources), expected);
}

#[test]
fn composition_reuses_complete_program() {
    let sources = vec![composition_tone(500), composition_tone(1_000)];
    let expected = composition_render(sources.clone());
    let mut session = StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    let mut reader = session
        .register_program(
            rpt_advanced_core::media::MediaProgram {
                primary: sources,
                morse: vec![],
            },
            false,
        )
        .unwrap();
    session.start().unwrap();
    for _ in 0..2 {
        reader.start();
        assert_eq!(collect_samples(reader.as_mut(), &mut [0.0; 97]), expected);
        reader.cancel();
    }
}

#[test]
fn composition_one_shot_rewind_keeps_its_producer_until_completion() {
    let sources = vec![composition_tone(500), composition_tone(1_000)];
    let expected = composition_render(sources.clone());
    let mut session = StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    let mut reader = session
        .register_program(
            rpt_advanced_core::media::MediaProgram {
                primary: sources,
                morse: vec![],
            },
            true,
        )
        .unwrap();
    session.start().unwrap();
    reader.start();
    let mut heard = false;
    for _ in 0..10_000 {
        if matches!(reader.render(&mut [0.0; 17]), PcmRead::Samples(_)) {
            heard = true;
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(heard);
    reader.rewind();
    assert_eq!(collect_samples(reader.as_mut(), &mut [0.0; 97]), expected);
}

#[test]
fn playback_timeout_hold_preserves_one_shot_source_through_priority_playback() {
    let mut session = StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    let reader = session
        .register_program(MediaProgram::single(composition_tone(500)), true)
        .unwrap();
    let job = session.requests.pop().unwrap();
    let control = Arc::clone(&job.control);
    session.jobs.push(job);
    let mut identifier = session
        .register_program(MediaProgram::single(composition_tone(1_000)), false)
        .unwrap();
    session.start().unwrap();
    let mut playback = rpt_advanced_core::audio::Playback::new_stream(reader);
    let mut prefix = [0.0; 17];
    let mut heard = false;
    for _ in 0..1_000 {
        if playback.render(false, &mut prefix) == prefix.len() {
            heard = true;
            break;
        }
        assert!(
            !playback.is_finished(),
            "status ended before its first partial output"
        );
        thread::sleep(Duration::from_millis(1));
    }
    assert!(heard, "status did not begin playback");
    assert_eq!(control.requested.load(Ordering::Acquire), 1);

    playback.restart(false);
    playback.defer(false);
    assert_eq!(control.requested.load(Ordering::Acquire), 0);

    identifier.start();
    let id_audio = collect_samples(identifier.as_mut(), &mut [0.0; 97]);
    assert_eq!(id_audio.len(), 480);
    assert!(id_audio.iter().any(|sample| sample.abs() > 0.1));
    identifier.cancel();

    let mut restarted = Vec::new();
    let mut output = [0.0; 97];
    for _ in 0..1_000 {
        let made = playback.render(false, &mut output);
        restarted.extend_from_slice(&output[..made]);
        if playback.is_finished() {
            break;
        }
        if made == 0 {
            thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(
        playback.outcome(),
        rpt_advanced_core::audio::PlaybackOutcome::Succeeded,
        "held one-shot source did not resume to completion"
    );
    assert_eq!(restarted.len(), 480);
    assert_eq!(&restarted[..prefix.len()], &prefix);
}

#[test]
fn held_status_terminal_cancel_and_drop_reclaim_one_shot_jobs() {
    for drop_reader in [false, true] {
        let (mut session, mut job, mut reader) = registered_file_job(fixture(48_000, 64, 0.25));
        job.one_shot = true;
        let control = Arc::clone(&job.control);
        session.jobs.push(job);
        session.start().unwrap();
        reader.start();
        // Hold a completed source with its reader still owned. Before the
        // converter tail is written, the first read may legally return a prefix.
        let limit = std::time::Instant::now() + Duration::from_secs(2);
        while control.completed.load(Ordering::Acquire) != 1 && std::time::Instant::now() < limit {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(control.completed.load(Ordering::Acquire), 1);
        assert_eq!(control.failed.load(Ordering::Acquire), 0);
        assert_eq!(control.consumer_outstanding.load(Ordering::Acquire), 1);
        assert!(matches!(
            render_until_terminal(reader.as_mut()),
            PcmRead::Samples(64) | PcmRead::FinalSamples(64)
        ));
        assert!(reader.defer_before_output());
        assert_eq!(control.requested.load(Ordering::Acquire), 0);

        let retained = if drop_reader {
            drop(reader);
            1
        } else {
            reader.cancel();
            2
        };
        for _ in 0..1_000 {
            if Arc::strong_count(&control) == retained {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            Arc::strong_count(&control),
            retained,
            "held one-shot recipe was not reclaimed after drop={drop_reader}"
        );
        assert_eq!(control.consumer_outstanding.load(Ordering::Acquire), 0);
    }
}

#[test]
fn composition_pending_successor_keeps_playback_active() {
    let (mut producer, consumer) = InboundRing::open(48_000, InboundPolicy::Media).unwrap();
    producer.write(&[0.25; 8]).unwrap();
    drop(producer);
    let control = Arc::new(JobControl::default());
    let (mut ready_tx, ready) = RingBuffer::new(1);
    let (retired, mut retired_rx) = RingBuffer::new(1);
    ready_tx.push((1, 0, segment(consumer, 8))).unwrap();
    let reader = StreamReader {
        control,
        ready,
        retired,
        generation: 0,
        delay_remaining: 0,
        consumer: None,
        morse_available: false,
        fallback_morse_pending: false,
    };
    let mut playback = rpt_advanced_core::audio::Playback::new_stream(Box::new(reader));
    assert_eq!(playback.render(false, &mut [0.0; 16]), 8);
    drop(retired_rx.pop().unwrap());
    assert_eq!(playback.render(false, &mut [0.0; 16]), 0);
    assert!(playback.waiting_for_stream());
    assert_eq!(
        playback.outcome(),
        rpt_advanced_core::audio::PlaybackOutcome::Active
    );
    let (mut producer, consumer) = InboundRing::open(48_000, InboundPolicy::Media).unwrap();
    producer.write(&[0.5; 8]).unwrap();
    drop(producer);
    ready_tx.push((1, 0, segment(consumer, 8))).unwrap();
    assert_eq!(playback.render(false, &mut [0.0; 16]), 8);
    assert!(!playback.is_finished());
}

#[test]
fn morse_reused_stream_restart() {
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    let (_ready, ready) = RingBuffer::new(1);
    let (retired, _retired_rx) = RingBuffer::new(1);
    let reader = StreamReader {
        control: Arc::clone(&control),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: None,
        morse_available: true,
        fallback_morse_pending: false,
    };
    let mut playback = rpt_advanced_core::audio::Playback::new_stream(Box::new(reader));
    playback.restart(true);
    assert_eq!(playback.render(false, &mut [0.0]), 0);
    assert_eq!(
        control.fallback_morse.load(Ordering::Acquire),
        control.requested.load(Ordering::Acquire),
        "restart must keep the selected Morse generation"
    );
}

#[test]
fn morse_pending_retirement_gates_primary() {
    let (_, occupied) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (_, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (mut retired, mut retired_rx) = RingBuffer::new(1);
    retired.push((0, segment(occupied, u64::MAX))).unwrap();
    let (_ready, ready) = RingBuffer::new(1);
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    let reader = StreamReader {
        control: Arc::clone(&control),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(consumer, u64::MAX))),
        morse_available: true,
        fallback_morse_pending: false,
    };
    let mut playback = rpt_advanced_core::audio::Playback::new_stream(Box::new(reader));
    assert_eq!(playback.render(true, &mut [0.0]), 0);
    assert!(
        !playback.is_finished(),
        "retirement pressure is not a missing Morse fallback"
    );
    drop(retired_rx.pop().unwrap());
    assert_eq!(playback.render(false, &mut [0.0]), 0);
    assert!(!playback.is_finished());
    assert_eq!(
        control.fallback_morse.load(Ordering::Acquire),
        control.requested.load(Ordering::Acquire)
    );
}

#[test]
fn morse_late_primary_writes_rejected() {
    let (mut old_producer, old_consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (mut late_producer, late_consumer) =
        InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (mut ready_tx, ready) = RingBuffer::new(2);
    let (retired, mut retired_rx) = RingBuffer::new(2);
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    let mut reader = StreamReader {
        control: Arc::clone(&control),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(old_consumer, u64::MAX))),
        morse_available: true,
        fallback_morse_pending: false,
    };
    reader.select_morse_fallback();
    old_producer.write(&[0.75; 64]).unwrap();
    late_producer.write(&[0.75; 64]).unwrap();
    ready_tx
        .push((1, 0, segment(late_consumer, u64::MAX)))
        .unwrap();
    let mut output = [0.0; 16];
    assert_eq!(reader.render(&mut output), PcmRead::Pending);
    assert_eq!(output, [0.0; 16]);
    assert_eq!(retired_rx.pop().unwrap().0, 1);
    assert_eq!(retired_rx.pop().unwrap().0, 1);
    assert_eq!(control.requested.load(Ordering::Acquire), 2);
}

#[test]
fn morse_failed_stream_tail_is_not_success() {
    for provider_failure in [false, true] {
        let (mut producer, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
        producer.write(&[0.25; 8]).unwrap();
        let control = Arc::new(JobControl::default());
        control.requested.store(1, Ordering::Release);
        control.completed.store(1, Ordering::Release);
        if provider_failure {
            control.failed.store(1, Ordering::Release);
        }
        let (_ready, ready) = RingBuffer::new(1);
        let (retired, _retired_rx) = RingBuffer::new(1);
        let consumer = if provider_failure {
            consumer
        } else {
            crate::link::ring::tests::sample_then_fail_consumer()
        };
        let mut reader = StreamReader {
            control,
            ready,
            retired,
            generation: 1,
            delay_remaining: 0,
            consumer: Some((
                1,
                segment(consumer, if provider_failure { 8 } else { u64::MAX }),
            )),
            morse_available: false,
            fallback_morse_pending: false,
        };
        assert!(matches!(reader.render(&mut [0.0; 64]), PcmRead::Samples(n) if n > 0));
        assert_eq!(reader.render(&mut [0.0; 64]), PcmRead::Failed);
    }
}

#[test]
fn morse_switch_pending_cannot_retire_a_one_shot_job() {
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    control.completed.store(1, Ordering::Release);
    let (ready_tx, ready) = RingBuffer::new(1);
    let (mut retired, retired_rx) = RingBuffer::new(1);
    let (_, occupied) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (_, primary) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    retired.push((0, segment(occupied, u64::MAX))).unwrap();
    let mut reader = StreamReader {
        control: Arc::clone(&control),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(primary, u64::MAX))),
        morse_available: true,
        fallback_morse_pending: false,
    };
    let mut job = WorkerJob {
        source: WorkerSource::Program(MediaProgram::single(MediaSource::default())),
        control,
        ready: ready_tx,
        retired: retired_rx,
        handled: 1,
        one_shot: true,
    };
    assert_eq!(reader.select_morse_fallback(), MorseSwitch::Pending);
    let selected = job.control.requested.load(Ordering::Acquire);
    assert_eq!(reader.select_morse_fallback(), MorseSwitch::Pending);
    assert_eq!(job.control.requested.load(Ordering::Acquire), selected);
    assert_eq!(job.control.fallback_morse.load(Ordering::Acquire), selected);
    drop(job.retired.pop().unwrap());
    job.control.consumer_outstanding.store(0, Ordering::Release);
    assert!(
        !one_shot_done(&job),
        "pending Morse selection is not terminal cancellation"
    );
}

#[test]
fn morse_replacement_waits_for_late_primary_consumer() {
    let (mut session, marker, mut marker_reader) = registered_file_job(fixture(48000, 0, 0.0));
    marker_reader.start();
    let marker_control = Arc::clone(&marker.control);
    let control = Arc::new(JobControl::default());
    control.requested.store(2, Ordering::Release);
    control.fallback_morse.store(2, Ordering::Release);
    control.consumer_outstanding.store(1, Ordering::Release);
    let (mut ready_tx, ready) = RingBuffer::new(1);
    let (retired, retired_rx) = RingBuffer::new(1);
    let (mut old_producer, old_consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    old_producer.write(&[0.75; 64]).unwrap();
    ready_tx
        .push((1, 0, segment(old_consumer, u64::MAX)))
        .unwrap();
    let mut reader = StreamReader {
        control: Arc::clone(&control),
        ready,
        retired,
        generation: 2,
        delay_remaining: 0,
        consumer: None,
        morse_available: true,
        fallback_morse_pending: false,
    };
    let job = WorkerJob {
        source: WorkerSource::Program(MediaProgram::single(MediaSource {
            morse: Some(rpt_advanced_core::media::MorseSource {
                text: "E".into(),
                speed_wpm: 20,
                frequency_hz: 800.0,
                level_db: -6,
            }),
            ..MediaSource::default()
        })),
        control: Arc::clone(&control),
        ready: ready_tx,
        retired: retired_rx,
        handled: 1,
        one_shot: true,
    };
    let requests = Inbox::default();
    let file = Arc::clone(&session.file);
    let speech = Arc::clone(&session.speech);
    let stopping = Arc::clone(&session.stopping);
    session.worker = Some(thread::spawn(move || {
        schedule(
            vec![job, marker],
            requests,
            (file, speech),
            stopping,
            Arc::new(Lifecycle::new().unwrap()),
            #[cfg(target_os = "linux")]
            None,
            #[cfg(target_os = "linux")]
            None,
        );
    }));
    // The second job confirms that the worker visited the replacement before audio drains ready.
    for _ in 0..1000 {
        if marker_control.completed.load(Ordering::Acquire) == 1 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(marker_control.completed.load(Ordering::Acquire), 1);
    assert_eq!(
        control.failed.load(Ordering::Acquire),
        0,
        "a late primary endpoint must not fail replacement publication"
    );
    let pcm = collect_samples(&mut reader, &mut [0.0; 64]);
    assert!((2880..=2882).contains(&pcm.len()));
    assert!(
        pcm.iter().all(|sample| sample.abs() < 0.6),
        "no old primary PCM"
    );
}

#[test]
fn morse_final_samples_retire_producer_without_an_extra_read() {
    let control = Arc::new(JobControl::default());
    control.completed.store(1, Ordering::Release);
    let (mut producer, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    producer.write(&[0.25; 8]).unwrap();
    let (_ready, ready) = RingBuffer::new(1);
    let (retired, mut retired_rx) = RingBuffer::new(1);
    let reader = StreamReader {
        control: Arc::clone(&control),
        ready,
        retired,
        generation: 0,
        delay_remaining: 0,
        consumer: Some((1, segment(consumer, 8))),
        morse_available: true,
        fallback_morse_pending: false,
    };
    let mut playback = rpt_advanced_core::audio::Playback::new_stream(Box::new(reader));
    assert!(playback.render(false, &mut [0.0; 64]) > 0);
    assert_eq!(
        playback.outcome(),
        rpt_advanced_core::audio::PlaybackOutcome::Succeeded
    );
    assert_eq!(control.cancelled.load(Ordering::Acquire), 1);
    assert_eq!(retired_rx.pop().unwrap().0, 1);
}

#[derive(Default)]
struct StreamingGate {
    entered: AtomicBool,
    released: AtomicBool,
    exited: AtomicBool,
}

struct ReleaseStreamingRead(Arc<StreamingGate>);

impl Drop for ReleaseStreamingRead {
    fn drop(&mut self) {
        self.0.released.store(true, Ordering::Release);
    }
}

struct Fixture {
    open_code: i32,
    null_handle: bool,
    rate: u32,
    first_read_code: i32,
    later_read_code: i32,
    first_count: usize,
    later_count: usize,
    invalid_count: bool,
    sample: f32,
    invalid_sample: bool,
    nan_sample: bool,
    cancel_after_first_read: bool,
    cancel_after_later_read: bool,
    reads: AtomicUsize,
    streaming_gate: Option<Arc<StreamingGate>>,
}

fn fixture(rate: u32, first_count: usize, sample: f32) -> Fixture {
    Fixture {
        open_code: 0,
        null_handle: false,
        rate,
        first_read_code: 0,
        later_read_code: 0,
        first_count,
        later_count: 0,
        invalid_count: false,
        sample,
        invalid_sample: false,
        nan_sample: false,
        cancel_after_first_read: false,
        cancel_after_later_read: false,
        reads: AtomicUsize::new(0),
        streaming_gate: None,
    }
}

#[test]
fn job_cancellation_checks_stop_generation_and_explicit_cancel() {
    let control = JobControl::default();
    let stopping = AtomicBool::new(false);
    control.requested.store(7, Ordering::Release);
    assert!(!control.is_cancelled(&stopping, 7));
    assert!(control.is_cancelled(&stopping, 8));

    control.cancelled.store(7, Ordering::Release);
    assert!(control.is_cancelled(&stopping, 7));
    control.cancelled.store(0, Ordering::Release);
    stopping.store(true, Ordering::Release);
    assert!(control.is_cancelled(&stopping, 7));
}

fn fixture_context(fixture: Fixture, open_file: bool, open_speech: bool) -> Arc<Context> {
    let handle = Box::into_raw(Box::new(fixture)).cast::<c_void>();
    Arc::new(Context {
        pcm: Default::default(),
        // SAFETY: Box::into_raw returns a non-null aligned fixture pointer.
        handle: unsafe { std::ptr::NonNull::new_unchecked(handle) },
        destroy: destroy_fixture_context,
        step_stream: read_fixture_stream,
        close_stream: close_test_stream,
        open_file: open_file.then_some(open_fixture_file),
        fixture_prompts: false,
        open_speech: open_speech.then_some(open_fixture_speech),
    })
}

fn registered_file_job(file: Fixture) -> (StationSession, WorkerJob, Box<dyn PcmStreamReader>) {
    let file = fixture_context(file, true, false);
    let speech = context(None);
    let mut session =
        StationSession::new("1000".into(), 1, Arc::clone(&file), Arc::clone(&speech)).unwrap();
    let reader = session
        .register(MediaSource {
            file: Some("test.wav".into()),
            ..MediaSource::default()
        })
        .unwrap();
    let job = session.jobs.pop().unwrap();
    (session, job, reader)
}

fn failed_ring_open(
    _: u32,
    _: InboundPolicy,
) -> Result<(InboundProducer, InboundConsumer), crate::link::ring::RingError> {
    Err(crate::link::ring::RingError)
}

fn failed_delay_open(
    _: u32,
    _: InboundPolicy,
) -> Result<(InboundProducer, InboundConsumer), crate::link::ring::RingError> {
    Ok(crate::link::ring::tests::failed_output_delay_endpoints())
}

fn failed_push_open(
    _: u32,
    _: InboundPolicy,
) -> Result<(InboundProducer, InboundConsumer), crate::link::ring::RingError> {
    Ok(crate::link::ring::tests::failed_endpoints())
}

fn fail_after_initial_push_open(
    _: u32,
    _: InboundPolicy,
) -> Result<(InboundProducer, InboundConsumer), crate::link::ring::RingError> {
    Ok(crate::link::ring::tests::fail_after_initial_push_endpoints())
}

unsafe extern "C" fn destroy_fixture_context(handle: *mut c_void) {
    // SAFETY: fixture_context transfers exactly one Box allocation to this callback.
    drop(unsafe { Box::from_raw(handle.cast::<Fixture>()) });
}

unsafe fn open_fixture(context: *const c_void, output: *mut *mut c_void) -> i32 {
    // SAFETY: the owning Context keeps its fixture alive through the synchronous call.
    let fixture = unsafe { &*context.cast::<Fixture>() };
    if fixture.open_code != 0 {
        return fixture.open_code;
    }
    unsafe {
        *output = if fixture.null_handle {
            ptr::null_mut()
        } else {
            Box::into_raw(Box::new((context, Some(fixture.rate)))).cast()
        };
    }
    0
}

unsafe extern "C" fn open_fixture_file(
    context: *const c_void,
    _: *const std::ffi::c_char,
    _: *const ffi::rptadv_media_cancellation,
    output: *mut *mut c_void,
) -> i32 {
    // SAFETY: forwarded unchanged to the fixture's synchronous open helper.
    unsafe { open_fixture(context, output) }
}

unsafe extern "C" fn open_null_handle_file(
    _: *const c_void,
    _: *const std::ffi::c_char,
    _: *const ffi::rptadv_media_cancellation,
    output: *mut *mut c_void,
) -> i32 {
    // SAFETY: the test provides a live, writable stream result.
    unsafe {
        *output = ptr::null_mut();
    }
    0
}

unsafe extern "C" fn open_fixture_speech(
    context: *const c_void,
    _: *const ffi::rptadv_media_speech_request,
    _: *const ffi::rptadv_media_cancellation,
    output: *mut *mut c_void,
) -> i32 {
    // SAFETY: forwarded unchanged to the fixture's synchronous open helper.
    unsafe { open_fixture(context, output) }
}

unsafe extern "C" fn read_fixture_stream(
    handle: *mut c_void,
    cancellation: *const ffi::rptadv_media_cancellation,
    output: *mut f32,
    capacity: usize,
    event: *mut ffi::rptadv_media_step,
) -> i32 {
    // SAFETY: the stream handle borrows its owning fixture Context.
    let (context, rate) = unsafe { &mut *handle.cast::<(*const c_void, Option<u32>)>() };
    if let Some(rate) = rate.take() {
        unsafe {
            *event = ffi::rptadv_media_step {
                kind: 1,
                sample_rate_hz: rate,
                samples: 0,
            };
        }
        return 0;
    }
    let fixture = unsafe { &*context.cast::<Fixture>() };
    let first = fixture.reads.fetch_add(1, Ordering::AcqRel) == 0;
    let code = if first {
        fixture.first_read_code
    } else {
        fixture.later_read_code
    };
    if code != 0 {
        return code;
    }
    if !first {
        if let Some(gate) = &fixture.streaming_gate {
            gate.entered.store(true, Ordering::Release);
            if !gate.released.load(Ordering::Acquire) {
                unsafe {
                    *event = ffi::rptadv_media_step {
                        kind: 0,
                        sample_rate_hz: 0,
                        samples: 0,
                    };
                }
                return 0;
            }
            gate.exited.store(true, Ordering::Release);
        }
    }
    if (first && fixture.cancel_after_first_read) || (!first && fixture.cancel_after_later_read) {
        // SAFETY: worker open/read callbacks borrow the live worker cancellation value.
        let cancellation = unsafe { &*(*cancellation).context.cast::<Cancellation<'_>>() };
        cancellation
            .control
            .cancelled
            .store(cancellation.generation, Ordering::Release);
    }
    let samples = if first {
        fixture.first_count
    } else {
        fixture.later_count
    };
    unsafe {
        let count = if fixture.invalid_count {
            capacity + 1
        } else {
            samples
        };
        *event = ffi::rptadv_media_step {
            kind: if count == 0 { 3 } else { 2 },
            sample_rate_hz: 0,
            samples: count,
        };
        if !fixture.invalid_count {
            std::slice::from_raw_parts_mut(output, samples).fill(if fixture.nan_sample {
                f32::NAN
            } else if fixture.invalid_sample {
                2.0
            } else {
                fixture.sample
            });
        }
    }
    0
}

unsafe extern "C" fn open_test_file(
    _: *const c_void,
    _: *const std::ffi::c_char,
    _: *const ffi::rptadv_media_cancellation,
    output: *mut *mut c_void,
) -> i32 {
    unsafe {
        *output = Box::into_raw(Box::new((ptr::null::<c_void>(), Some(48000u32)))).cast();
    }
    0
}

unsafe extern "C" fn read_test_file(
    handle: *mut c_void,
    _: *const ffi::rptadv_media_cancellation,
    output: *mut f32,
    capacity: usize,
    event: *mut ffi::rptadv_media_step,
) -> i32 {
    let (_, rate) = unsafe { &mut *handle.cast::<(*const c_void, Option<u32>)>() };
    if let Some(rate) = rate.take() {
        unsafe {
            *event = ffi::rptadv_media_step {
                kind: 1,
                sample_rate_hz: rate,
                samples: 0,
            };
        }
        return 0;
    }
    if READS.fetch_add(1, Ordering::AcqRel) == 0 {
        unsafe {
            std::slice::from_raw_parts_mut(output, capacity).fill(0.25);
            *event = ffi::rptadv_media_step {
                kind: 2,
                sample_rate_hz: 0,
                samples: capacity,
            };
        }
        return 0;
    }
    READING.store(true, Ordering::Release);
    let kind = if RELEASE_READ.load(Ordering::Acquire) {
        3
    } else {
        0
    };
    unsafe {
        *event = ffi::rptadv_media_step {
            kind,
            sample_rate_hz: 0,
            samples: 0,
        };
    }
    0
}

unsafe extern "C" fn close_test_stream(handle: *mut c_void) {
    drop(unsafe { Box::from_raw(handle.cast::<(*const c_void, Option<u32>)>()) });
}
unsafe extern "C" fn destroy_test_context(_: *mut c_void) {}

struct ReleaseRead;
impl Drop for ReleaseRead {
    fn drop(&mut self) {
        RELEASE_READ.store(true, Ordering::Release);
    }
}

fn context(
    open_file: Option<
        unsafe extern "C" fn(
            *const c_void,
            *const std::ffi::c_char,
            *const ffi::rptadv_media_cancellation,
            *mut *mut c_void,
        ) -> i32,
    >,
) -> Arc<Context> {
    Arc::new(Context {
        pcm: Default::default(),
        handle: std::ptr::NonNull::new(std::ptr::dangling_mut::<c_void>()).unwrap(),
        destroy: destroy_test_context,
        step_stream: read_test_file,
        close_stream: close_test_stream,
        open_file,
        fixture_prompts: false,
        open_speech: None,
    })
}

#[test]
fn producer_streams_first_pcm_while_provider_is_still_decoding() {
    let gate = Arc::new(StreamingGate::default());
    let mut file = fixture(48_000, STREAM_CHUNK, 0.25);
    file.streaming_gate = Some(Arc::clone(&gate));
    let mut session = StationSession::new(
        "1000".into(),
        1,
        fixture_context(file, true, false),
        context(None),
    )
    .unwrap();
    let _release = ReleaseStreamingRead(Arc::clone(&gate));
    let mut reader = session
        .register(MediaSource {
            file: Some("memory.wav".into()),
            ..MediaSource::default()
        })
        .unwrap();
    session.start().unwrap();
    reader.start();

    for _ in 0..1000 {
        if gate.entered.load(Ordering::Acquire) {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        gate.entered.load(Ordering::Acquire),
        "provider must enter its blocked second read"
    );
    let mut output = [0.0; 64];
    assert!(!gate.exited.load(Ordering::Acquire));
    assert!(matches!(reader.render(&mut output), PcmRead::Samples(count) if count != 0));
    assert!((output[0] - 0.25).abs() < 0.003);
    assert!(
        !gate.exited.load(Ordering::Acquire),
        "audio must reach the consumer while the provider remains blocked"
    );
    gate.released.store(true, Ordering::Release);
    let mut finished = false;
    for _ in 0..1000 {
        match reader.render(&mut output) {
            PcmRead::Samples(_) | PcmRead::FinalSamples(_) | PcmRead::Pending => {
                thread::sleep(Duration::from_millis(1));
            }
            PcmRead::Finished => {
                finished = true;
                break;
            }
            PcmRead::Failed => panic!("valid streamed media failed"),
        }
    }
    assert!(
        finished,
        "stream must finish after source EOF and ring drain"
    );
}

#[test]
fn speech_prepares_every_fragment_before_starting_playback() {
    for (text, blocked) in [
        ("First. Second.", c"Second."),
        ("“Ready?” Wait!", c"Wait!"),
        ("准备好了吗？！请发送。", c"请发送。"),
        ("\u{2066}Ready.\u{2069} Wait.", c"Wait."),
        ("K G zero B P", c"G"),
        ("Node \u{2066}5,0,6,3,1,5\u{2069}.", c"0"),
    ] {
        verify_speech_boundary(&[text], blocked);
    }
    verify_speech_boundary(&["First.", "Second."], c"Second.");
}

fn verify_speech_boundary(segments: &[&str], blocked: &'static std::ffi::CStr) {
    struct SpeechFixture {
        blocked: &'static std::ffi::CStr,
        fragments: [Fixture; 2],
    }
    unsafe extern "C" fn close_context(handle: *mut c_void) {
        drop(unsafe { Box::from_raw(handle.cast::<SpeechFixture>()) });
    }
    unsafe extern "C" fn open_speech(
        handle: *const c_void,
        request: *const ffi::rptadv_media_speech_request,
        _: *const ffi::rptadv_media_cancellation,
        output: *mut *mut c_void,
    ) -> i32 {
        let text = unsafe { std::ffi::CStr::from_ptr((*request).text) };
        let fixture = unsafe { &*handle.cast::<SpeechFixture>() };
        let fragment = &fixture.fragments[usize::from(text == fixture.blocked)];
        fragment.reads.store(0, Ordering::Release);
        unsafe { open_fixture(ptr::from_ref(fragment).cast(), output) }
    }
    let gate = Arc::new(StreamingGate::default());
    let mut second = fixture(48_000, 1_024, 0.1);
    second.streaming_gate = Some(Arc::clone(&gate));
    let context_speech = Arc::new(Context {
        pcm: Default::default(),
        handle: std::ptr::NonNull::new(
            Box::into_raw(Box::new(SpeechFixture {
                blocked,
                fragments: [fixture(48_000, 1_024, 0.25), second],
            }))
            .cast(),
        )
        .unwrap(),
        destroy: close_context,
        fixture_prompts: false,
        open_speech: Some(open_speech),
        open_file: None,
        step_stream: read_fixture_stream,
        close_stream: close_test_stream,
    });
    let mut session = StationSession::new("1000".into(), 1, context(None), context_speech).unwrap();
    let _release = ReleaseStreamingRead(Arc::clone(&gate));
    let mut reader = session
        .register_program(
            MediaProgram {
                primary: segments
                    .iter()
                    .map(|&text| MediaSource {
                        speech: Some(rpt_advanced_core::media::SpeechSource {
                            text: text.into(),
                            model: "test.onnx".into(),
                            speed_percent: 100,
                            level_db: 0,
                        }),
                        ..MediaSource::default()
                    })
                    .collect(),
                morse: vec![],
            },
            false,
        )
        .unwrap();
    session.start().unwrap();
    reader.start();
    for _ in 0..1000 {
        if gate.entered.load(Ordering::Acquire) {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        gate.entered.load(Ordering::Acquire),
        "second fragment was not requested"
    );
    let mut output = [0.0; 64];
    let mut audible = false;
    for _ in 0..1000 {
        if matches!(reader.render(&mut output), PcmRead::Samples(count) if count != 0) {
            audible = true;
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(!gate.exited.load(Ordering::Acquire));
    assert!(
        !audible,
        "Speech started before all fragments were ready for {segments:?}"
    );
    gate.released.store(true, Ordering::Release);
    if !audible {
        for _ in 0..1000 {
            if matches!(reader.render(&mut output), PcmRead::Samples(count) if count != 0) {
                audible = true;
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
    assert!(audible && (output[0] - 0.25).abs() < 0.003);
}

#[test]
fn composition_late_speech_failure_or_cancellation_emits_no_partial_audio() {
    let speech = |text: &str| MediaSource {
        speech: Some(rpt_advanced_core::media::SpeechSource {
            text: text.into(),
            model: "voice.onnx".into(),
            speed_percent: 100,
            level_db: 0,
        }),
        ..MediaSource::default()
    };
    for cancel in [false, true] {
        let gate = Arc::new(StreamingGate::default());
        let mut later = fixture(48_000, 1_024, 0.1);
        if cancel {
            later.streaming_gate = Some(Arc::clone(&gate));
        } else {
            later.first_read_code = 1;
        }
        let mut session = StationSession::new(
            "1000".into(),
            1,
            fixture_context(fixture(48_000, 1_024, 0.25), true, false),
            fixture_context(later, false, true),
        )
        .unwrap();
        let _release = ReleaseStreamingRead(Arc::clone(&gate));
        let mut first = speech("First part.");
        first.file = Some("first.wav".into());
        let mut reader = session
            .register_program(
                MediaProgram {
                    primary: vec![first, speech("Second part.")],
                    morse: vec![],
                },
                false,
            )
            .unwrap();
        let mut job = session.jobs.pop().unwrap();
        let control = Arc::clone(&job.control);
        reader.start();

        let mut task = std::pin::pin!(produce(
            &mut job,
            1,
            (&session.file, &session.speech),
            &session.stopping,
            &session.lifecycle,
            InboundRing::open,
            #[cfg(target_os = "linux")]
            None,
        ));
        let mut cx = std::task::Context::from_waker(Waker::noop());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut cancelled = false;
        let mut output = [0.0; 64];
        loop {
            if cancel && !cancelled && gate.entered.load(Ordering::Acquire) {
                assert_eq!(reader.render(&mut output), PcmRead::Pending);
                reader.cancel();
                gate.released.store(true, Ordering::Release);
                cancelled = true;
            }
            if task.as_mut().poll(&mut cx).is_ready() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "preflight did not finish"
            );
            thread::sleep(Duration::from_millis(1));
        }

        // SAFETY: the session retains both boxed fixtures through these reads.
        let first = unsafe { &*session.file.handle.as_ptr().cast::<Fixture>() };
        let later = unsafe { &*session.speech.handle.as_ptr().cast::<Fixture>() };
        assert_eq!(first.reads.load(Ordering::Acquire), 1);
        assert!(later.reads.load(Ordering::Acquire) > 0);
        assert_eq!(cancelled, cancel);
        assert_eq!(control.consumer_outstanding.load(Ordering::Acquire), 0);
        if cancel {
            assert_eq!(control.failed.load(Ordering::Acquire), 0);
            assert_eq!(control.completed.load(Ordering::Acquire), 0);
            assert_eq!(reader.render(&mut output), PcmRead::Pending);
        } else {
            assert_eq!(reader.render(&mut output), PcmRead::Failed);
        }
        assert_eq!(output, [0.0; 64]);
    }
}

#[test]
fn station_worker_starts_even_without_preconfigured_media() {
    let mut session = StationSession::new(
        "1000".into(),
        1,
        context(Some(open_test_file)),
        context(None),
    )
    .unwrap();

    session.start().unwrap();

    assert!(session.worker.is_some());
}

#[test]
fn startup_source_count_is_not_limited_by_live_status_capacity() {
    let mut session = StationSession::new(
        "1000".into(),
        1,
        context(Some(open_test_file)),
        context(None),
    )
    .unwrap();
    let readers = (0..17)
        .map(|_| {
            session
                .register(MediaSource {
                    file: Some("memory.wav".into()),
                    ..MediaSource::default()
                })
                .unwrap()
        })
        .collect::<Vec<_>>();

    assert_eq!(readers.len(), 17);
}

#[test]
fn file_open_failure_falls_back_to_streamed_speech_with_provider_gain() {
    let mut file = fixture(48000, 0, 0.0);
    file.open_code = 1;
    let file = fixture_context(file, true, false);
    let speech = fixture_context(fixture(48000, 16, 0.25), false, true);
    let mut session = StationSession::new("1000".into(), 1, file, speech).unwrap();
    session.start().unwrap();
    let mut reader = session
        .register_once(MediaSource {
            file: Some("missing.wav".into()),
            speech: Some(rpt_advanced_core::media::SpeechSource {
                text: "fallback".into(),
                model: "voice.onnx".into(),
                speed_percent: 100,
                level_db: -6,
            }),
            provider_gain_db: -6,
            ..MediaSource::default()
        })
        .unwrap();
    reader.start();

    let samples = collect_samples(reader.as_mut(), &mut [0.0; 64]);
    assert!(
        samples
            .iter()
            .any(|sample| (*sample - 0.0628).abs() < 0.003)
    );
}

#[test]
fn rejected_live_media_registration_leaves_the_next_prompt_playable() {
    let mut probe = Vec::<Option<Slot>>::new();
    probe.try_reserve(1).unwrap();
    let reserve_bytes = probe.capacity() * std::mem::size_of::<Option<Slot>>();

    for started in [false, true] {
        let file = fixture_context(fixture(48_000, 256, 0.25), true, false);
        let mut session = StationSession::new("1000".into(), 1, file, context(None)).unwrap();
        let source = MediaSource {
            file: Some("test.wav".into()),
            ..MediaSource::default()
        };
        let mut refused = session.register_once(source.clone()).unwrap();
        let refused_control = Arc::clone(&session.requests.0.lock().unwrap()[0].control);
        if started {
            refused.start();
        }
        let mut successor = session.register_once(source).unwrap();
        successor.start();

        let requests = session.requests.clone();
        let file = Arc::clone(&session.file);
        let speech = Arc::clone(&session.speech);
        let stopping = Arc::clone(&session.stopping);
        let lifecycle = Arc::clone(&session.lifecycle);
        session.worker = Some(thread::spawn(move || {
            // Refuse only the live scheduler's first expansion, after both valid
            // requests have reached its inbox from the station owner.
            crate::fixture::fail_allocation(reserve_bytes, || {
                schedule(
                    Vec::new(),
                    requests,
                    (file, speech),
                    stopping,
                    lifecycle,
                    #[cfg(target_os = "linux")]
                    None,
                    #[cfg(target_os = "linux")]
                    None,
                );
            });
        }));

        let samples = collect_samples(successor.as_mut(), &mut [0.0; 64]);
        assert!(samples.iter().any(|sample| *sample > 0.2));
        assert_eq!(refused.render(&mut [0.0; 64]), PcmRead::Failed);
        assert_eq!(
            refused_control.failed.load(Ordering::Acquire),
            u64::from(started)
        );

        session.stopping.store(true, Ordering::Release);
        session.worker.take().unwrap().join().unwrap();
    }
}

#[test]
fn worker_loop_reclaims_consumer_after_stream_generation_is_cancelled() {
    READS.store(0, Ordering::Release);
    READING.store(false, Ordering::Release);
    RELEASE_READ.store(false, Ordering::Release);
    let _release = ReleaseRead;
    let file = context(Some(open_test_file));
    let speech = context(None);
    let mut session =
        StationSession::new("1000".into(), 1, Arc::clone(&file), Arc::clone(&speech)).unwrap();
    let mut reader = session
        .register(MediaSource {
            file: Some("memory.wav".into()),
            ..MediaSource::default()
        })
        .unwrap();
    let job = session.jobs.pop().unwrap();
    reader.start();
    let control = Arc::clone(&job.control);
    let stopping = Arc::new(AtomicBool::new(false));
    let worker_stopping = Arc::clone(&stopping);
    let requests = Inbox::default();
    let worker = thread::spawn(move || {
        schedule(
            vec![job],
            requests,
            (file, speech),
            worker_stopping,
            Arc::new(Lifecycle::new().unwrap()),
            #[cfg(target_os = "linux")]
            None,
            #[cfg(target_os = "linux")]
            None,
        )
    });

    for _ in 0..1_000 {
        if READING.load(Ordering::Acquire) {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(READING.load(Ordering::Acquire));
    assert!(matches!(
        reader.render(&mut [0.0; 64]),
        PcmRead::Samples(64)
    ));
    control.cancelled.store(1, Ordering::Release);
    assert_eq!(reader.render(&mut [0.0; 64]), PcmRead::Pending);

    for _ in 0..1_000 {
        if control.consumer_outstanding.load(Ordering::Acquire) == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(control.consumer_outstanding.load(Ordering::Acquire) == 0);
    stopping.store(true, Ordering::Release);
    worker.join().unwrap();
}

#[test]
fn producer_cancelled_during_a_failed_stream_write_is_not_reported_as_failure() {
    let mut later = fixture(48000, 8, 0.25);
    later.later_count = 8;
    let (session, mut job, mut reader) = registered_file_job(later);
    reader.start();
    crate::link::ring::tests::set_cancel_on_failed_push(&job.control.cancelled, 1, 1);

    run_job(
        &mut job,
        1,
        &session.file,
        &session.speech,
        &session.stopping,
        crate::link::ring::tests::cancel_on_push_open,
    );

    assert_eq!(job.control.cancelled.load(Ordering::Acquire), 1);
    assert_eq!(job.control.failed.load(Ordering::Acquire), 0);
    assert_eq!(job.control.completed.load(Ordering::Acquire), 0);
}

#[test]
fn producer_cancelled_after_a_successful_later_pcm_write_never_completes() {
    let mut later = fixture(48000, 8, 0.25);
    later.later_count = 8;
    let (session, mut job, mut reader) = registered_file_job(later);
    reader.start();
    crate::link::ring::tests::set_cancel_on_push(&job.control.cancelled, 1, 1, false);

    run_job(
        &mut job,
        1,
        &session.file,
        &session.speech,
        &session.stopping,
        crate::link::ring::tests::cancel_on_push_open,
    );

    assert_eq!(job.control.cancelled.load(Ordering::Acquire), 1);
    assert_eq!(job.control.failed.load(Ordering::Acquire), 0);
    assert_eq!(job.control.completed.load(Ordering::Acquire), 0);
    let mut output = [0.0; 64];
    assert_eq!(reader.render(&mut output), PcmRead::Pending);
    assert!(output.iter().all(|sample| *sample == 0.0));
    reader.cancel();
    reclaim(&job.control, &mut job.retired);
    assert_eq!(job.control.consumer_outstanding.load(Ordering::Acquire), 0);
}

#[test]
fn cancellation_releases_a_completed_job_waiting_for_reader_retirement() {
    let (session, mut job, mut reader) = registered_file_job(fixture(48000, 8, 0.25));
    reader.start();
    let control = Arc::clone(&job.control);
    let file = Arc::clone(&session.file);
    let speech = Arc::clone(&session.speech);
    let stopping = Arc::clone(&session.stopping);
    let worker = thread::spawn(move || {
        run_job(&mut job, 1, &file, &speech, &stopping, InboundRing::open);
    });

    for _ in 0..1_000 {
        if control.completed.load(Ordering::Acquire) == 1 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(control.completed.load(Ordering::Acquire), 1);
    control.cancelled.store(1, Ordering::Release);
    worker.join().unwrap();
    drop(reader);
}

#[test]
fn empty_file_output_falls_back_to_speech() {
    let file = fixture_context(fixture(48000, 0, 0.0), true, false);
    let speech = fixture_context(fixture(48000, 16, 0.25), false, true);
    let mut session = StationSession::new("1000".into(), 1, file, speech).unwrap();
    session.start().unwrap();
    let mut reader = session
        .register_once(MediaSource {
            file: Some("empty.wav".into()),
            speech: Some(rpt_advanced_core::media::SpeechSource {
                text: "fallback".into(),
                model: "voice.onnx".into(),
                speed_percent: 100,
                level_db: -6,
            }),
            ..MediaSource::default()
        })
        .unwrap();
    reader.start();

    assert!(
        collect_samples(reader.as_mut(), &mut [0.0; 64])
            .iter()
            .any(|sample| (*sample - 0.1253).abs() < 0.003)
    );
}

#[test]
fn empty_or_failed_speech_reads_fall_through_to_tone() {
    let mut failed = fixture(48000, 8, 0.25);
    failed.first_read_code = 1;
    for speech in [fixture(48000, 0, 0.0), failed] {
        let mut session = StationSession::new(
            "1000".into(),
            1,
            context(None),
            fixture_context(speech, false, true),
        )
        .unwrap();
        session.start().unwrap();
        let mut reader = session
            .register_once(MediaSource {
                speech: Some(rpt_advanced_core::media::SpeechSource {
                    text: "empty".into(),
                    model: "voice.onnx".into(),
                    speed_percent: 100,
                    level_db: -6,
                }),
                tone: Some(rpt_advanced_core::media::ToneSource {
                    sequence: "500/100".into(),
                    level_db: -6,
                }),
                ..MediaSource::default()
            })
            .unwrap();
        reader.start();
        assert!(
            collect_samples(reader.as_mut(), &mut [0.0; 64])
                .iter()
                .any(|sample| sample.abs() > 0.1)
        );
    }
}

#[test]
fn refused_provider_setup_plays_a_tone_and_leaves_the_next_file_playable() {
    let lifecycle = Lifecycle::new().unwrap();
    let file = fixture_context(fixture(48_000, 32, 0.25), true, false);
    let speech = context(None);
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    let stopping = Arc::new(AtomicBool::new(false));
    let source = MediaSource {
        file: Some("test.wav".into()),
        tone: Some(rpt_advanced_core::media::ToneSource {
            sequence: "500/100".into(),
            level_db: -6,
        }),
        ..MediaSource::default()
    };
    let reserve_bytes = Lifecycle::first_submission_allocation_bytes();

    for refuse in [true, false] {
        let mut pcm = [0.0; STREAM_CHUNK];
        let (stream, count) = {
            let mut open = std::pin::pin!(open_source(
                &source,
                (&file, &speech),
                (&control, 1),
                &stopping,
                &lifecycle,
                &mut pcm,
                #[cfg(target_os = "linux")]
                None,
            ));
            let mut cx = std::task::Context::from_waker(Waker::noop());
            if refuse {
                // Only the registry reservation on this worker turn fails.
                let first =
                    crate::fixture::fail_allocation(reserve_bytes, || open.as_mut().poll(&mut cx));
                assert!(first.is_pending());
            }
            let timeout = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Poll::Ready(result) = open.as_mut().poll(&mut cx) {
                    break result.expect("one valid source must open");
                }
                assert!(std::time::Instant::now() < timeout, "media setup timed out");
                thread::sleep(Duration::from_millis(1));
            }
        };
        if refuse {
            assert!(matches!(stream, WorkerStream::Tone(_)));
            assert!(pcm[..count].iter().any(|sample| *sample < -0.2));
            assert_eq!(Arc::strong_count(&file), 1);
        } else {
            assert!(matches!(stream, WorkerStream::Provider(..)));
            assert_eq!(count, 32);
            assert_eq!(pcm[..count], [0.25; 32]);
        }
    }
    lifecycle.drain_station(&stopping);
    assert_eq!(Arc::strong_count(&file), 1);
}

#[test]
fn invalid_file_stream_outputs_fall_through_to_tone() {
    for file in [
        {
            let mut file = fixture(48000, 8, 0.25);
            file.null_handle = true;
            file
        },
        fixture(7000, 8, 0.25),
        fixture(192001, 8, 0.25),
        {
            let mut file = fixture(48000, 8, 0.25);
            file.invalid_count = true;
            file
        },
        {
            let mut file = fixture(48000, 8, 0.25);
            file.invalid_sample = true;
            file
        },
        {
            let mut file = fixture(48000, 8, 0.25);
            file.nan_sample = true;
            file
        },
        {
            let mut file = fixture(48000, 8, 0.25);
            file.first_read_code = 1;
            file
        },
    ] {
        let mut session = StationSession::new(
            "1000".into(),
            1,
            fixture_context(file, true, false),
            context(None),
        )
        .unwrap();
        session.start().unwrap();
        let mut reader = session
            .register_once(MediaSource {
                file: Some("bad.wav".into()),
                tone: Some(rpt_advanced_core::media::ToneSource {
                    sequence: "500/100".into(),
                    level_db: -6,
                }),
                ..MediaSource::default()
            })
            .unwrap();
        reader.start();

        let samples = collect_samples(reader.as_mut(), &mut [0.0; 64]);
        assert!(samples.iter().any(|sample| sample.abs() > 0.1));
    }
}

#[test]
fn file_stream_open_validates_handles_and_inclusive_rate_bounds() {
    let control = JobControl::default();
    let stopping = AtomicBool::new(false);
    let cancellation = Cancellation {
        control: &control,
        stopping: &stopping,
        generation: 1,
    };
    let open_file = |ctx: &Arc<Context>, path: &Path, cancel: &Cancellation<'_>| {
        let path = super::super::path_string(path)?;
        let raw = raw_cancellation(cancel);
        let mut stream = ctx.open(|out| unsafe {
            (ctx.open_file.unwrap())(ctx.handle.as_ptr(), path.as_ptr(), &raw, out)
        })?;
        stream.await_format(&raw)?;
        Ok::<_, MediaError>(stream)
    };
    for file in [fixture(8000, 1, 0.25), fixture(192000, 1, 0.25)] {
        let context = fixture_context(file, true, false);
        assert!(open_file(&context, Path::new("test.wav"), &cancellation).is_ok());
    }
    for file in [fixture(7999, 1, 0.25), fixture(192001, 1, 0.25)] {
        let context = fixture_context(file, true, false);
        assert!(matches!(
            open_file(&context, Path::new("test.wav"), &cancellation),
            Err(MediaError::InvalidOutput)
        ));
    }
    let mut context = fixture_context(fixture(48000, 1, 0.25), true, false);
    Arc::get_mut(&mut context)
        .map(|context| context.open_file = Some(open_null_handle_file))
        .expect("fixture context is unshared");
    assert!(matches!(
        open_file(&context, Path::new("test.wav"), &cancellation),
        Err(MediaError::InvalidOutput)
    ));
}

#[test]
fn stream_validation_requires_a_handle_and_an_inclusive_rate() {
    let valid_stream = |handle: *mut c_void, rate: u32| {
        let mut f = fixture(rate, 1, 0.25);
        f.null_handle = handle.is_null();
        let context = fixture_context(f, true, false);
        let cancelled = rpt_advanced_core::media::Cancellation::default();
        let raw = super::super::raw_cancellation(&cancelled);
        let opened = context.open(|out| unsafe {
            (context.open_file.unwrap())(context.handle.as_ptr(), c"x".as_ptr(), &raw, out)
        });
        opened
            .and_then(|mut stream| stream.await_format(&raw))
            .is_ok()
    };
    let handle = std::hint::black_box(std::ptr::NonNull::<u8>::dangling().as_ptr().cast());
    for (handle, rate, valid) in [
        (std::ptr::null_mut(), 48_000, false),
        (handle, 8_000, true),
        (handle, 192_000, true),
        (handle, 7_999, false),
        (handle, 192_001, false),
    ] {
        assert_eq!(
            valid_stream(std::hint::black_box(handle), std::hint::black_box(rate)),
            valid
        );
    }
}

#[test]
fn invalid_speech_rate_falls_back_to_morse() {
    let mut session = StationSession::new(
        "1000".into(),
        1,
        context(None),
        fixture_context(fixture(192001, 8, 0.25), false, true),
    )
    .unwrap();
    session.start().unwrap();
    let mut reader = session
        .register_once(MediaSource {
            speech: Some(rpt_advanced_core::media::SpeechSource {
                text: "fallback".into(),
                model: "voice.onnx".into(),
                speed_percent: 100,
                level_db: -6,
            }),
            morse: Some(rpt_advanced_core::media::MorseSource {
                text: "E".into(),
                speed_wpm: 20,
                frequency_hz: 800.0,
                level_db: -6,
            }),
            ..MediaSource::default()
        })
        .unwrap();
    reader.start();

    assert!((2_880..=2_882).contains(&collect_stream(reader.as_mut(), &mut [0.0; 64])));
}

#[test]
fn pad_test_long_reply_streams_speech_and_morse_fallback() {
    let catalog = rpt_advanced_core::messages::MessageCatalog::from_sources(
        "en-US",
        crate::fixture::english::ENGLISH,
        None,
    )
    .unwrap();
    let forms = catalog.format_pad_test(&"*".repeat(127), true).unwrap();
    assert!(forms.tts.len() > 127 && forms.morse.len() > 127);
    for speech_rate in [48000, 192001] {
        let mut session = StationSession::new(
            "1000".into(),
            1,
            context(None),
            fixture_context(fixture(speech_rate, 960, 0.25), false, true),
        )
        .unwrap();
        session.start().unwrap();
        let mut reader = session
            .register_once(MediaSource {
                speech: Some(rpt_advanced_core::media::SpeechSource {
                    text: forms.tts.clone(),
                    model: "voice.onnx".into(),
                    speed_percent: 100,
                    level_db: -6,
                }),
                morse: Some(rpt_advanced_core::media::MorseSource {
                    text: forms.morse.clone(),
                    speed_wpm: 20,
                    frequency_hz: 800.0,
                    level_db: -6,
                }),
                ..MediaSource::default()
            })
            .unwrap();
        reader.start();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let mut output = [0.0; 960];
            let _ = reader.render(&mut output);
            if output.iter().any(|sample| *sample != 0.0) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no streamed pad reply at speech rate {speech_rate}"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

#[test]
fn active_producer_streams_tone_then_morse_fallback_on_fresh_registration() {
    let mut session = StationSession::new(
        "1000".into(),
        1,
        context(Some(open_test_file)),
        context(None),
    )
    .unwrap();
    session.start().unwrap();
    let source = MediaSource {
        tone: Some(rpt_advanced_core::media::ToneSource {
            sequence: "500/100".into(),
            level_db: -6,
        }),
        morse: Some(rpt_advanced_core::media::MorseSource {
            text: "E".into(),
            speed_wpm: 20,
            frequency_hz: 800.0,
            level_db: -6,
        }),
        ..MediaSource::default()
    };
    let mut reader = session
        .register_once(source.clone())
        .expect("runtime telemetry can be submitted to the active producer");
    reader.start();

    let mut output = [0.0; 64];
    assert!((4_800..=4_802).contains(&collect_stream(reader.as_mut(), &mut output)));
    drop(reader);

    let mut reader = session
        .register_once(source)
        .expect("a fresh telemetry stream can be submitted to the active producer");
    reader.start();
    assert_eq!(reader.select_morse_fallback(), MorseSwitch::Selected);
    assert!((2_880..=2_882).contains(&collect_stream(reader.as_mut(), &mut output)));
}

#[test]
fn receive_present_before_first_playback_selects_morse_fallback() {
    let mut session = StationSession::new(
        "1000".into(),
        1,
        context(Some(open_test_file)),
        context(None),
    )
    .unwrap();
    session.start().unwrap();
    let mut reader = session
        .register_once(MediaSource {
            tone: Some(rpt_advanced_core::media::ToneSource {
                sequence: "500/100".into(),
                level_db: -6,
            }),
            morse: Some(rpt_advanced_core::media::MorseSource {
                text: "E".into(),
                speed_wpm: 20,
                frequency_hz: 800.0,
                level_db: -6,
            }),
            ..MediaSource::default()
        })
        .unwrap();

    assert_eq!(reader.select_morse_fallback(), MorseSwitch::Selected);
    reader.start();

    let mut output = [0.0; 64];
    assert!((2_880..=2_882).contains(&collect_stream(reader.as_mut(), &mut output)));
}

fn collect_samples(reader: &mut dyn PcmStreamReader, output: &mut [f32]) -> Vec<f32> {
    let mut samples = Vec::new();
    for _ in 0..10_000 {
        match reader.render(output) {
            PcmRead::Samples(count) | PcmRead::FinalSamples(count) => {
                samples.extend_from_slice(&output[..count]);
            }
            PcmRead::Pending => thread::sleep(Duration::from_millis(1)),
            PcmRead::Finished => return samples,
            PcmRead::Failed => panic!("configured producer source failed"),
        }
    }
    panic!("stream did not finish");
}

fn collect_stream(reader: &mut dyn PcmStreamReader, output: &mut [f32]) -> usize {
    collect_samples(reader, output).len()
}

#[test]
fn a_held_prompt_reader_allows_another_station_prompt_to_start() {
    fn read_audible(reader: &mut dyn PcmStreamReader) -> bool {
        let until = std::time::Instant::now() + Duration::from_secs(1);
        let mut output = [0.0; 16];
        while std::time::Instant::now() < until {
            match reader.render(&mut output) {
                PcmRead::Samples(n) | PcmRead::FinalSamples(n) => {
                    if output[..n].iter().any(|sample| sample.abs() > 0.02) {
                        return true;
                    }
                }
                PcmRead::Pending => thread::sleep(Duration::from_millis(1)),
                PcmRead::Finished => return false,
                PcmRead::Failed => panic!("station prompt producer failed"),
            }
        }
        false
    }

    let mut session = StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    session.start().unwrap();
    let mut first = session
        .register_program(MediaProgram::single(composition_tone(500)), true)
        .unwrap();
    first.start();
    assert!(
        read_audible(first.as_mut()),
        "first prompt never became audible"
    );
    let mut second = session
        .register_program(MediaProgram::single(composition_tone(1_000)), true)
        .unwrap();
    second.start();

    // Leave the first reader alive at its current position while polling the second.
    let concurrent = read_audible(second.as_mut());
    let first_tail = collect_samples(first.as_mut(), &mut [0.0; 64]);
    let second_tail = collect_samples(second.as_mut(), &mut [0.0; 64]);
    let first_resumed = first_tail.iter().any(|sample| sample.abs() > 0.02);
    let second_valid = second_tail.iter().any(|sample| sample.abs() > 0.02);
    drop((first, second));
    drop(session);

    assert!(
        first_resumed && second_valid,
        "both independent prompts must finish audibly"
    );
    eprintln!(
        "PRIVATE_PROMPT_FAIR first_ready=true second_while_first_held={concurrent} first_resumed={first_resumed} second_valid={second_valid}"
    );
    assert!(
        concurrent,
        "a held caller prompt must not delay an independent ready prompt"
    );
}

#[test]
fn prepared_native_parrot_recording_uses_the_station_media_ring() {
    let mut session = StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    session.start().unwrap();
    let mut reader = session
        .register_prepared(PreparedAudio::new(48_000, vec![0.25; 512]).unwrap())
        .unwrap();
    reader.start();

    let samples = collect_samples(reader.as_mut(), &mut [0.0; 64]);
    assert!(samples.len() >= 512);
    assert!(samples.iter().any(|sample| (*sample - 0.25).abs() < 0.003));
}

#[test]
fn prepared_media_rejects_registration_before_start_after_stop_and_out_of_range_rate() {
    let audio = PreparedAudio::new(48_000, vec![0.25; 8]).unwrap();
    let mut before_start =
        StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    assert_eq!(
        before_start.register_prepared(audio.clone()).err(),
        Some(MediaError::InvalidRequest)
    );

    let mut stopped = StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    stopped.start().unwrap();
    stopped.stopping.store(true, Ordering::Release);
    assert_eq!(
        stopped.register_prepared(audio).err(),
        Some(MediaError::InvalidRequest)
    );
    drop(stopped);

    let mut invalid_rate =
        StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    invalid_rate.start().unwrap();
    assert_eq!(
        invalid_rate
            .register_prepared(PreparedAudio::new(7_999, vec![0.25; 8]).unwrap())
            .err(),
        Some(MediaError::InvalidRequest)
    );
}

#[test]
fn media_worker_reclaims_retired_consumer_after_one_shot_playback() {
    let (session, mut job, mut reader) = registered_file_job(fixture(48_000, 8, 0.25));
    job.one_shot = true;
    reader.start();
    let control = Arc::clone(&job.control);
    let file = Arc::clone(&session.file);
    let speech = Arc::clone(&session.speech);
    let stopping = Arc::new(AtomicBool::new(false));
    let worker_stopping = Arc::clone(&stopping);
    let requests = Inbox::default();
    let worker = thread::spawn(move || {
        schedule(
            vec![job],
            requests,
            (file, speech),
            worker_stopping,
            Arc::new(Lifecycle::new().unwrap()),
            #[cfg(target_os = "linux")]
            None,
            #[cfg(target_os = "linux")]
            None,
        )
    });

    assert!(!collect_samples(reader.as_mut(), &mut [0.0; 64]).is_empty());
    for _ in 0..1_000 {
        if control.consumer_outstanding.load(Ordering::Acquire) == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(control.consumer_outstanding.load(Ordering::Acquire) == 0);
    stopping.store(true, Ordering::Release);
    worker.join().unwrap();
}

#[test]
fn reader_fills_requested_output_from_available_ring_samples() {
    let (mut producer, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    assert_eq!(producer.write(&[0.25; 4096]).unwrap(), 4096);
    let delay = producer.output_delay_samples().unwrap();
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    control.completed.store(1, Ordering::Release);
    let (_ready, ready_rx) = RingBuffer::new(1);
    let (retired, _retired_rx) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control,
        ready: ready_rx,
        retired,
        generation: 1,
        delay_remaining: delay,
        consumer: Some((1, segment(consumer, 4096))),
        morse_available: false,
        fallback_morse_pending: false,
    };
    let mut output = [0.0; 4];

    assert_eq!(reader.render(&mut output), PcmRead::Samples(4));
    assert!(
        output.iter().all(|sample| (*sample - 0.25).abs() < 0.003),
        "delay={delay}; output={output:?}"
    );
}

#[test]
fn reader_returns_pending_or_partial_samples_while_a_live_producer_is_empty() {
    let (mut producer, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (_ready, ready) = RingBuffer::new(1);
    let (retired, _retired_rx) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(consumer, 1))),
        morse_available: false,
        fallback_morse_pending: false,
    };
    assert_eq!(reader.render(&mut [0.0; 8]), PcmRead::Pending);

    producer.write(&[0.25; 4096]).unwrap();
    let mut output = [0.0; 8];
    assert_eq!(reader.render(&mut output), PcmRead::Samples(1));
    assert_eq!(&output[1..], &[0.0; 7]);
}

#[test]
fn reader_preserves_error_and_completion_states() {
    let failed = crate::link::ring::tests::failed_sample_consumer();
    let (_ready, ready) = RingBuffer::new(1);
    let (retired, mut retired_rx) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(failed, u64::MAX))),
        morse_available: false,
        fallback_morse_pending: false,
    };
    assert_eq!(reader.render(&mut [0.0; 1]), PcmRead::Failed);
    drop(retired_rx.pop().unwrap());

    let consumer = crate::link::ring::tests::sample_then_fail_consumer();
    let (_ready, ready) = RingBuffer::new(1);
    let (retired, mut retired_rx) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(consumer, u64::MAX))),
        morse_available: false,
        fallback_morse_pending: false,
    };
    let mut output = [0.0; 2];
    assert_eq!(reader.render(&mut output), PcmRead::Samples(1));
    assert_eq!(output[0], 0.25);
    assert_eq!(reader.render(&mut output), PcmRead::Failed);
    drop(retired_rx.pop().unwrap());
}

#[test]
fn failed_reader_keeps_its_consumer_when_the_retirement_queue_is_full() {
    let (_unused, occupied) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let failed = crate::link::ring::tests::failed_sample_consumer();
    let (mut retired, mut retired_rx) = RingBuffer::new(1);
    retired.push((0, segment(occupied, u64::MAX))).unwrap();
    let (_ready, ready) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(failed, u64::MAX))),
        morse_available: false,
        fallback_morse_pending: false,
    };

    assert_eq!(reader.render(&mut [0.0; 1]), PcmRead::Pending);
    assert!(reader.consumer.is_some());
    assert_eq!(reader.render(&mut [0.0; 960]), PcmRead::Pending);
    drop(retired_rx.pop().unwrap());
    assert_eq!(reader.render(&mut [0.0; 960]), PcmRead::Failed);
    assert!(reader.consumer.is_none());
}

#[test]
fn cancel_retires_a_consumer_published_before_callback_acquired_it() {
    let (_producer, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    let (mut ready, ready_rx) = RingBuffer::new(1);
    let (retired, mut retired_rx) = RingBuffer::new(1);
    ready.push((1, 0, segment(consumer, u64::MAX))).unwrap();
    let mut reader = StreamReader {
        control,
        ready: ready_rx,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: None,
        morse_available: false,
        fallback_morse_pending: false,
    };

    reader.cancel();

    assert_eq!(retired_rx.pop().unwrap().0, 1);
}

#[test]
fn cancel_preserves_ready_owners_when_retirement_is_backpressured() {
    let (_unused, occupied) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (_unused, ready_consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (mut retired, _retired_rx) = RingBuffer::new(1);
    retired.push((0, segment(occupied, u64::MAX))).unwrap();
    let (mut ready_tx, ready) = RingBuffer::new(1);
    ready_tx
        .push((1, 0, segment(ready_consumer, u64::MAX)))
        .unwrap();
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: None,
        morse_available: false,
        fallback_morse_pending: false,
    };

    reader.cancel();

    assert!(reader.consumer.is_some());
}

#[test]
fn active_fallback_waits_when_a_consumer_cannot_be_retired() {
    let (_unused, occupied) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (_unused, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (mut retired, _retired_rx) = RingBuffer::new(1);
    retired.push((0, segment(occupied, u64::MAX))).unwrap();
    let (_ready, ready) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(consumer, u64::MAX))),
        morse_available: true,
        fallback_morse_pending: false,
    };

    assert_eq!(reader.select_morse_fallback(), MorseSwitch::Pending);
    assert_eq!(reader.generation, 2);
    assert!(reader.consumer.is_some());
}

#[test]
fn morse_fallback_retains_a_ready_consumer_when_retirement_is_full() {
    let (_unused, occupied) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (_unused, ready_consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (mut retired, _retired_rx) = RingBuffer::new(1);
    retired.push((0, segment(occupied, u64::MAX))).unwrap();
    let (mut ready_tx, ready) = RingBuffer::new(1);
    ready_tx
        .push((1, 0, segment(ready_consumer, u64::MAX)))
        .unwrap();
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: None,
        morse_available: true,
        fallback_morse_pending: false,
    };

    assert_eq!(reader.select_morse_fallback(), MorseSwitch::Pending);
    assert_eq!(reader.generation, 2);
    assert!(reader.consumer.is_some());
}

#[test]
fn morse_fallback_retires_primary_but_keeps_a_ready_replacement() {
    let (_unused, active_consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (_unused, ready_consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (retired, mut retired_rx) = RingBuffer::new(2);
    let (mut ready_tx, ready) = RingBuffer::new(1);
    ready_tx
        .push((2, 0, segment(ready_consumer, u64::MAX)))
        .unwrap();
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(active_consumer, u64::MAX))),
        morse_available: true,
        fallback_morse_pending: false,
    };

    assert_eq!(reader.select_morse_fallback(), MorseSwitch::Selected);
    assert_eq!(reader.generation, 2);
    assert_eq!(
        reader.consumer.as_ref().map(|(generation, _)| *generation),
        Some(2)
    );
    assert_eq!(retired_rx.pop().unwrap().0, 1);
    assert!(retired_rx.pop().is_err());
}

#[test]
fn stream_reader_reports_empty_cancelled_pending_and_failed_states() {
    let control = Arc::new(JobControl::default());
    let (_ready, ready_rx) = RingBuffer::new(1);
    let (retired, _retired_rx) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control: Arc::clone(&control),
        ready: ready_rx,
        retired,
        generation: 0,
        delay_remaining: 0,
        consumer: None,
        morse_available: false,
        fallback_morse_pending: false,
    };
    let mut output = [0.0; 1];

    assert_eq!(reader.render(&mut []), PcmRead::Pending);
    assert_eq!(reader.render(&mut output), PcmRead::Pending);
    reader.start();
    assert_eq!(reader.render(&mut output), PcmRead::Pending);
    control.failed.store(reader.generation, Ordering::Release);
    assert_eq!(reader.render(&mut output), PcmRead::Failed);
    control
        .cancelled
        .store(reader.generation, Ordering::Release);
    assert_eq!(reader.render(&mut output), PcmRead::Pending);

    control.registration_failed.store(true, Ordering::Release);
    output.fill(0.25);
    assert_eq!(reader.render(&mut output), PcmRead::Failed);
    assert_eq!(output, [0.25]);
}

#[test]
fn stream_reader_discards_stale_consumers_and_preserves_backpressured_owners() {
    let (mut source, stale_consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    source.write(&[0.5; 8]).unwrap();
    let (mut retired_source, retired_consumer) =
        InboundRing::open(48000, InboundPolicy::Media).unwrap();
    retired_source.write(&[0.25; 8]).unwrap();
    let (mut retired, mut retired_rx) = RingBuffer::new(1);
    retired
        .push((7, segment(retired_consumer, u64::MAX)))
        .unwrap();
    let (mut ready_tx, ready) = RingBuffer::new(1);
    ready_tx
        .push((1, 0, segment(stale_consumer, u64::MAX)))
        .unwrap();
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 2,
        delay_remaining: 0,
        consumer: None,
        morse_available: false,
        fallback_morse_pending: false,
    };
    let mut output = [0.0; 2];

    assert_eq!(reader.render(&mut output), PcmRead::Pending);
    assert!(reader.consumer.is_some());
    assert!(output.iter().all(|sample| *sample == 0.0));
    assert_eq!(retired_rx.pop().unwrap().0, 7);
    drop((source, retired_source));
}

#[test]
fn acquiring_a_stale_ready_consumer_retains_it_when_reclaimer_is_full() {
    let (_unused, stale) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (_unused, occupied) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    let (mut retired, _retired_rx) = RingBuffer::new(1);
    retired.push((0, segment(occupied, u64::MAX))).unwrap();
    let (mut ready_tx, ready) = RingBuffer::new(1);
    ready_tx.push((1, 0, segment(stale, u64::MAX))).unwrap();
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 2,
        delay_remaining: 0,
        consumer: None,
        morse_available: false,
        fallback_morse_pending: false,
    };

    assert_eq!(reader.render(&mut [0.0; 1]), PcmRead::Pending);
    assert_eq!(reader.consumer.as_ref().unwrap().0, 1);
}

#[test]
fn render_retires_a_consumer_from_an_older_generation() {
    let (mut producer, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    producer.write(&[0.25; 8]).unwrap();
    let (_ready, ready) = RingBuffer::new(1);
    let (retired, mut retired_rx) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control: Arc::new(JobControl::default()),
        ready,
        retired,
        generation: 2,
        delay_remaining: 0,
        consumer: Some((1, segment(consumer, u64::MAX))),
        morse_available: false,
        fallback_morse_pending: false,
    };

    assert_eq!(reader.render(&mut [0.0; 1]), PcmRead::Pending);
    assert_eq!(retired_rx.pop().unwrap().0, 1);
}

#[test]
fn render_keeps_a_completed_consumer_when_retirement_queue_is_full() {
    for (budget, expected) in [(0, PcmRead::Pending), (1, PcmRead::Samples(1))] {
        let (mut producer, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
        producer.write(&[0.25; 4096]).unwrap();
        let (mut retired, mut retired_rx) = RingBuffer::new(1);
        let (_unused_producer, placeholder) =
            InboundRing::open(48000, InboundPolicy::Media).unwrap();
        retired.push((0, segment(placeholder, u64::MAX))).unwrap();
        let control = Arc::new(JobControl::default());
        control.completed.store(1, Ordering::Release);
        let (_ready, ready) = RingBuffer::new(1);
        let mut reader = StreamReader {
            control,
            ready,
            retired,
            generation: 1,
            delay_remaining: 0,
            consumer: Some((1, segment(consumer, budget))),
            morse_available: false,
            fallback_morse_pending: false,
        };

        let mut output = [42.0; 2];
        assert_eq!(reader.render(&mut output), expected);
        assert_eq!(output[0] == 42.0, budget == 0);
        assert_eq!(output[1], 42.0);
        assert!(reader.consumer.is_some());
        drop(retired_rx.pop().unwrap().1);
        assert_eq!(reader.render(&mut output), PcmRead::Finished);
    }
}

#[test]
fn fallback_is_unavailable_without_morse_and_pending_until_first_start() {
    let control = Arc::new(JobControl::default());
    let (_ready, ready) = RingBuffer::new(1);
    let (retired, _retired_rx) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control,
        ready,
        retired,
        generation: 0,
        delay_remaining: 0,
        consumer: None,
        morse_available: false,
        fallback_morse_pending: false,
    };
    assert_eq!(reader.select_morse_fallback(), MorseSwitch::Unavailable);

    reader.morse_available = true;
    assert_eq!(reader.select_morse_fallback(), MorseSwitch::Selected);
    reader.start();
    assert_eq!(reader.control.fallback_morse.load(Ordering::Acquire), 1);
}

#[test]
fn producer_reports_failure_when_all_configured_sources_fail() {
    let mut file = fixture(48000, 0, 0.0);
    file.open_code = 1;
    let mut speech = fixture(48000, 0, 0.0);
    speech.open_code = 1;
    let mut session = StationSession::new(
        "1000".into(),
        1,
        fixture_context(file, true, false),
        fixture_context(speech, false, true),
    )
    .unwrap();
    session.start().unwrap();
    let mut reader = session
        .register_once(MediaSource {
            file: Some("missing.wav".into()),
            speech: Some(rpt_advanced_core::media::SpeechSource {
                text: "fallback".into(),
                model: "voice.onnx".into(),
                speed_percent: 100,
                level_db: -6,
            }),
            ..MediaSource::default()
        })
        .unwrap();
    reader.start();

    assert_eq!(render_until_terminal(reader.as_mut()), PcmRead::Failed);
}

#[test]
fn empty_morse_output_fails_only_after_every_source_is_exhausted() {
    let mut session = StationSession::new("1000".into(), 1, context(None), context(None)).unwrap();
    session.start().unwrap();
    let mut reader = session
        .register_once(MediaSource {
            morse: Some(rpt_advanced_core::media::MorseSource {
                text: " ".into(),
                speed_wpm: 20,
                frequency_hz: 800.0,
                level_db: -6,
            }),
            ..MediaSource::default()
        })
        .unwrap();
    reader.start();

    assert_eq!(render_until_terminal(reader.as_mut()), PcmRead::Failed);
}

#[test]
fn producer_reports_ring_open_delay_and_initial_write_failures() {
    for open in [failed_ring_open, failed_delay_open, failed_push_open] {
        let (session, mut job, mut reader) = registered_file_job(fixture(48000, 8, 0.25));
        reader.start();
        run_job(
            &mut job,
            1,
            &session.file,
            &session.speech,
            &session.stopping,
            open,
        );
        assert_eq!(job.control.failed.load(Ordering::Acquire), 1);
        assert_eq!(job.control.completed.load(Ordering::Acquire), 1);
        assert!(job.control.consumer_outstanding.load(Ordering::Acquire) == 0);
        assert_eq!(reader.render(&mut [0.0; 64]), PcmRead::Failed);
    }
}

#[test]
fn producer_reports_a_full_ready_queue_without_leaking_its_consumer() {
    let (session, mut job, mut reader) = registered_file_job(fixture(48000, 8, 0.25));
    let (_, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    job.ready.push((0, 0, segment(consumer, u64::MAX))).unwrap();
    reader.start();

    run_job(
        &mut job,
        1,
        &session.file,
        &session.speech,
        &session.stopping,
        InboundRing::open,
    );

    assert_eq!(job.control.failed.load(Ordering::Acquire), 1);
    assert_eq!(job.control.completed.load(Ordering::Acquire), 1);
    assert!(job.control.consumer_outstanding.load(Ordering::Acquire) == 0);
    assert_eq!(reader.render(&mut [0.0; 64]), PcmRead::Failed);
}

#[test]
fn local_id_stays_due_while_failed_file_pcm_drains() {
    use rpt_advanced_core::controller::{
        ControllerSettings, CourtesySettings, Identifier, NodeController, PlaybackPolicy,
        PreparedMedia, TelemetryPhase,
    };

    // Drive only work the actual playout reader requested, one producer visit at a time.
    fn requested<'a>(
        session: &'a StationSession,
        job: &'a mut WorkerJob,
    ) -> impl Future<Output = ()> + 'a {
        let generation = job.control.requested.load(Ordering::Acquire);
        assert_eq!(generation, 1);
        produce(
            job,
            generation,
            (&session.file, &session.speech),
            &session.stopping,
            &session.lifecycle,
            InboundRing::open,
            #[cfg(target_os = "linux")]
            None,
        )
    }

    // Opening the fixture uses the normal lifecycle thread. Wait for publication,
    // without advancing the station sample clock or assuming an open latency.
    fn advance(mut task: Pin<&mut impl Future<Output = ()>>, ready: impl Fn() -> bool) {
        let mut cx = std::task::Context::from_waker(Waker::noop());
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while !ready() {
            assert!(std::time::Instant::now() < until);
            assert!(task.as_mut().poll(&mut cx).is_pending());
            thread::yield_now();
        }
    }

    let mut file = fixture(48_000, 480, 0.25);
    file.later_read_code = 1;
    let (mut session, mut file_job, message) = registered_file_job(file);
    let source = MediaSource {
        morse: Some(composition_morse("N0CALL")),
        ..MediaSource::default()
    };
    let reference = composition_render(vec![source.clone()]);
    assert_eq!(reference.len(), 73 * 2_880); // 73 dot units at 20 WPM.
    let id = session.register(source).unwrap();
    let mut id_job = session.jobs.pop().unwrap();
    let (mut node, mut control) = NodeController::new(
        ControllerSettings::default(),
        vec![Identifier {
            media: PreparedMedia::new_stream(id).unwrap(),
            interval_ms: 1_000,
            priority: 1,
            first_key_only: false,
            regardless_of_activity: true,
            polite_maximum_wait_ms: None,
        }],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();

    // The original ID interval expires halfway through the admitted 10 ms file.
    // Advance the controller exclusively through ordinary 48 kHz audio callbacks.
    let mut render = |out: &mut [f32]| node.process_audio(false, false, &[], out);
    assert!(!render(&mut vec![0.0; 48_000 - 241]));
    let report = PreparedMedia::new_stream(message)
        .unwrap()
        .with_playback_policy(PlaybackPolicy::default());
    assert!(control.queue_prepared_status(report));
    assert!(!render(&mut [0.0]));
    let mut cx = std::task::Context::from_waker(Waker::noop());
    let state = Arc::clone(&file_job.control);
    let mut file_task = std::pin::pin!(requested(&session, &mut file_job));
    advance(file_task.as_mut(), || {
        state.consumer_outstanding.load(Ordering::Acquire) == 1
    });
    let mut pcm = [0.0; 480];
    assert!(render(&mut pcm[..120]));
    assert_eq!(state.failed.load(Ordering::Acquire), 0);
    advance(file_task.as_mut(), || {
        state.failed.load(Ordering::Acquire) == 1
    });
    assert_eq!(id_job.control.requested.load(Ordering::Acquire), 0);
    assert!(render(&mut pcm[120..]));
    assert!(pcm.iter().all(|&s| (s - 0.25).abs() < 0.003));
    assert_eq!(id_job.control.requested.load(Ordering::Acquire), 0);

    // Report the failed read only after draining. The next tick can start the ID.
    let mut boundary = [0.0; 2];
    for sample in &mut boundary {
        assert!(render(std::slice::from_mut(sample)));
    }
    assert_eq!(boundary, [0.0; 2]);
    assert!(file_task.as_mut().poll(&mut cx).is_ready());
    let id_state = Arc::clone(&id_job.control);
    let mut id_task = std::pin::pin!(requested(&session, &mut id_job));
    advance(id_task.as_mut(), || {
        id_state.consumer_outstanding.load(Ordering::Acquire) == 1
    });
    for expected in reference.chunks(240) {
        assert!(id_task.as_mut().poll(&mut cx).is_pending());
        let mut actual = [0.0; 240];
        assert!(render(&mut actual[..expected.len()]));
        assert_eq!(&actual[..expected.len()], expected);
    }
    let mut release = [0.0; 2_400];
    assert!(render(&mut release[..2_399]));
    assert!(!render(&mut release[2_399..]));
    assert!(release.iter().all(|&s| s == 0.0));
    assert!(id_task.as_mut().poll(&mut cx).is_ready());

    let events: Vec<_> = std::iter::from_fn(|| control.take_telemetry_observation()).collect();
    assert!(!control.telemetry_observations_lost());
    assert_eq!(events.len(), 6);
    let (report, station) = (events[0].id, events[2].id);
    assert_ne!(report, station);
    for (event, (id, category, phase, sample)) in events.iter().zip([
        (report, "message", TelemetryPhase::Queued, 47_759),
        (report, "message", TelemetryPhase::Started, 47_760),
        (station, "id", TelemetryPhase::Queued, 48_000),
        (report, "message", TelemetryPhase::Failed, 48_240),
        (station, "id", TelemetryPhase::Started, 48_242),
        (station, "id", TelemetryPhase::Finished, 48_242 + 210_240),
    ]) {
        assert_eq!(
            (event.id, event.category, event.phase),
            (id, category, phase)
        );
        assert_eq!(event.audience, "local");
        assert_eq!(event.sample_position, sample);
    }
    assert_eq!(events[3].reason, Some("media_source"));
}

#[test]
fn producer_marks_late_read_streaming_write_and_padding_failures() {
    type RingOpener =
        fn(
            u32,
            InboundPolicy,
        ) -> Result<(InboundProducer, InboundConsumer), crate::link::ring::RingError>;

    let mut read_error = fixture(48000, 8, 0.25);
    read_error.later_read_code = 1;
    let mut stream_write_error = fixture(48000, 8, 0.25);
    stream_write_error.later_count = 8;
    let cases: Vec<(Fixture, RingOpener)> = vec![
        (read_error, InboundRing::open),
        (stream_write_error, fail_after_initial_push_open),
        (fixture(48000, 8, 0.25), fail_after_initial_push_open),
    ];
    for (file, open) in cases {
        let (session, mut job, mut reader) = registered_file_job(file);
        reader.start();
        let control = Arc::clone(&job.control);
        let file = Arc::clone(&session.file);
        let speech = Arc::clone(&session.speech);
        let stopping = Arc::clone(&session.stopping);
        let worker = thread::spawn(move || {
            run_job(&mut job, 1, &file, &speech, &stopping, open);
            job
        });

        let mut completed = false;
        for _ in 0..10_000 {
            match reader.render(&mut [0.0; 64]) {
                PcmRead::Pending => thread::sleep(Duration::from_millis(1)),
                PcmRead::Samples(_) | PcmRead::FinalSamples(_) => {}
                PcmRead::Finished | PcmRead::Failed => {
                    completed = true;
                    break;
                }
            }
        }
        assert!(completed, "media ring did not drain after provider failure");

        let job = worker.join().unwrap();
        assert_eq!(control.failed.load(Ordering::Acquire), 1);
        assert_eq!(control.completed.load(Ordering::Acquire), 1);
        assert!(job.control.consumer_outstanding.load(Ordering::Acquire) == 0);
    }
}

#[test]
fn producer_write_retries_zero_and_partial_acceptance() {
    let control = JobControl::default();
    control.requested.store(1, Ordering::Release);
    let stopping = AtomicBool::new(false);
    let cancellation = Cancellation {
        control: &control,
        stopping: &stopping,
        generation: 1,
    };
    for (producer, _) in [
        crate::link::ring::tests::zero_then_push_endpoints(),
        crate::link::ring::tests::partial_then_push_endpoints(),
    ] {
        let mut writer =
            FiniteWriter::new(producer, Arc::new(SegmentProgress::default()), 48000).unwrap();
        assert!(
            writer
                .write(&[0.25; 8], &|| control
                    .is_cancelled(cancellation.stopping, 1))
                .is_ok()
        );
    }
}

#[test]
fn producer_cancellation_stops_initial_and_later_write_paths_without_failure() {
    let mut initial = fixture(48000, 8, 0.25);
    initial.cancel_after_first_read = true;
    let (session, mut job, mut reader) = registered_file_job(initial);
    reader.start();
    run_job(
        &mut job,
        1,
        &session.file,
        &session.speech,
        &session.stopping,
        InboundRing::open,
    );
    assert_eq!(job.control.cancelled.load(Ordering::Acquire), 1);
    assert_eq!(job.control.failed.load(Ordering::Acquire), 0);
    assert!(job.control.consumer_outstanding.load(Ordering::Acquire) == 0);
    assert_eq!(job.control.completed.load(Ordering::Acquire), 0);

    let mut later = fixture(48000, 8, 0.25);
    later.cancel_after_later_read = true;
    let (session, mut job, mut reader) = registered_file_job(later);
    reader.start();
    run_job(
        &mut job,
        1,
        &session.file,
        &session.speech,
        &session.stopping,
        InboundRing::open,
    );
    assert_eq!(job.control.cancelled.load(Ordering::Acquire), 1);
    assert_eq!(job.control.failed.load(Ordering::Acquire), 0);
    assert_eq!(job.control.completed.load(Ordering::Acquire), 0);
}

#[test]
fn producer_cancellation_after_initial_and_padding_writes_is_not_failure() {
    let (session, mut job, mut reader) = registered_file_job(fixture(48000, 8, 0.25));
    reader.start();
    crate::link::ring::tests::set_cancel_on_push(&job.control.cancelled, 1, 0, false);
    run_job(
        &mut job,
        1,
        &session.file,
        &session.speech,
        &session.stopping,
        crate::link::ring::tests::cancel_on_push_open,
    );
    assert_eq!(job.control.cancelled.load(Ordering::Acquire), 1);
    assert_eq!(job.control.failed.load(Ordering::Acquire), 0);

    let (session, mut job, mut reader) = registered_file_job(fixture(48000, 8, 0.25));
    reader.start();
    crate::link::ring::tests::set_cancel_on_push(&job.control.cancelled, 1, 1, true);
    run_job(
        &mut job,
        1,
        &session.file,
        &session.speech,
        &session.stopping,
        crate::link::ring::tests::cancel_on_push_open,
    );
    assert_eq!(job.control.cancelled.load(Ordering::Acquire), 1);
    assert_eq!(job.control.failed.load(Ordering::Acquire), 0);
    assert_eq!(job.control.completed.load(Ordering::Acquire), 0);
}

#[test]
fn cancellation_during_an_empty_provider_read_does_not_publish_failure_or_fallback() {
    let mut file = fixture(48000, 0, 0.0);
    file.cancel_after_first_read = true;
    let mut session = StationSession::new(
        "1000".into(),
        1,
        fixture_context(file, true, false),
        fixture_context(fixture(48000, 8, 0.25), false, true),
    )
    .unwrap();
    let mut reader = session
        .register_once(MediaSource {
            file: Some("memory.wav".into()),
            speech: Some(rpt_advanced_core::media::SpeechSource {
                text: "cancelled".into(),
                model: "voice.onnx".into(),
                speed_percent: 100,
                level_db: -6,
            }),
            tone: Some(rpt_advanced_core::media::ToneSource {
                sequence: "500/100".into(),
                level_db: -6,
            }),
            morse: Some(rpt_advanced_core::media::MorseSource {
                text: "E".into(),
                speed_wpm: 20,
                frequency_hz: 800.0,
                level_db: -6,
            }),
            ..MediaSource::default()
        })
        .unwrap();
    session.start().unwrap();
    reader.start();
    // SAFETY: the session retains both fixture contexts until this test ends.
    let file = unsafe { &*session.file.handle.as_ptr().cast::<Fixture>() };
    // SAFETY: the session retains both fixture contexts until this test ends.
    let speech = unsafe { &*session.speech.handle.as_ptr().cast::<Fixture>() };
    for _ in 0..1000 {
        if file.reads.load(Ordering::Acquire) != 0 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(file.reads.load(Ordering::Acquire), 1);
    assert_eq!(speech.reads.load(Ordering::Acquire), 0);
    assert_eq!(reader.render(&mut [0.0; 64]), PcmRead::Pending);
}

fn render_until_terminal(reader: &mut dyn PcmStreamReader) -> PcmRead {
    for _ in 0..1000 {
        match reader.render(&mut [0.0; 64]) {
            PcmRead::Pending => thread::sleep(Duration::from_millis(1)),
            result => return result,
        }
    }
    panic!("media producer did not reach a terminal state");
}

#[test]
fn stream_reader_marks_partial_final_audio_and_retires_after_drain() {
    let (mut producer, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    producer.write(&[0.25; 8]).unwrap();
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    control.completed.store(1, Ordering::Release);
    let (_ready, ready) = RingBuffer::new(1);
    let (retired, mut retired_rx) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control,
        ready,
        retired,
        generation: 1,
        delay_remaining: 2,
        consumer: Some((1, segment(consumer, 8))),
        morse_available: false,
        fallback_morse_pending: false,
    };
    let mut output = [0.0; 32];

    assert!(matches!(reader.render(&mut output), PcmRead::FinalSamples(n) if n != 0));
    assert_eq!(reader.render(&mut output), PcmRead::Finished);
    assert_eq!(retired_rx.pop().unwrap().0, 1);
}

#[test]
fn one_shot_registration_validates_sources_queue_and_session_state() {
    assert_eq!(
        StationSession::new(String::new(), 1, context(None), context(None)).err(),
        Some(MediaError::InvalidRequest)
    );
    assert_eq!(
        StationSession::new("1000".into(), 0, context(None), context(None)).err(),
        Some(MediaError::InvalidRequest)
    );
    let mut session = StationSession::new(
        "1000".into(),
        1,
        context(Some(open_test_file)),
        context(None),
    )
    .unwrap();
    assert_eq!(
        session
            .register_program(
                MediaProgram {
                    primary: vec![],
                    morse: vec![composition_morse("E")],
                },
                false,
            )
            .err(),
        Some(MediaError::InvalidRequest)
    );
    assert_eq!(
        session.register(MediaSource::default()).err(),
        Some(MediaError::InvalidRequest)
    );
    for _ in 0..5 {
        session
            .register_once(MediaSource {
                morse: Some(rpt_advanced_core::media::MorseSource {
                    text: "E".into(),
                    speed_wpm: 20,
                    frequency_hz: 800.0,
                    level_db: -6,
                }),
                ..MediaSource::default()
            })
            .unwrap();
    }
}

#[test]
fn one_shot_jobs_finish_only_after_terminal_state_and_consumer_release() {
    let (_, mut job, _reader) = registered_file_job(fixture(48000, 8, 0.25));
    assert!(!one_shot_done(&job));

    job.one_shot = true;
    assert!(!one_shot_done(&job));
    job.control.abandoned.store(true, Ordering::Release);
    assert!(one_shot_done(&job));
    job.control.abandoned.store(false, Ordering::Release);

    job.handled = 1;
    assert!(!one_shot_done(&job));
    job.control.requested.store(1, Ordering::Release);
    job.control.completed.store(1, Ordering::Release);
    assert!(!one_shot_done(&job));
    job.control.completed.store(0, Ordering::Release);
    job.control.cancelled.store(1, Ordering::Release);
    assert!(one_shot_done(&job));
    job.control.cancelled.store(0, Ordering::Release);
    assert!(!one_shot_done(&job));
    job.control.consumer_outstanding.store(1, Ordering::Release);
    assert!(!one_shot_done(&job));
}

#[test]
fn session_rejects_invalid_media_and_duplicate_start_or_persistent_registration() {
    let mut session = StationSession::new(
        "1000".into(),
        1,
        context(Some(open_test_file)),
        context(None),
    )
    .unwrap();
    for source in [
        MediaSource {
            file: Some("bad\0path".into()),
            ..MediaSource::default()
        },
        MediaSource {
            speech: Some(rpt_advanced_core::media::SpeechSource {
                text: "bad\0text".into(),
                model: "model".into(),
                speed_percent: 100,
                level_db: -6,
            }),
            ..MediaSource::default()
        },
        MediaSource {
            speech: Some(rpt_advanced_core::media::SpeechSource {
                text: "text".into(),
                model: "model\0path".into(),
                speed_percent: 100,
                level_db: -6,
            }),
            ..MediaSource::default()
        },
        MediaSource {
            speech: Some(rpt_advanced_core::media::SpeechSource {
                text: "text".into(),
                model: "model".into(),
                speed_percent: 0,
                level_db: -6,
            }),
            ..MediaSource::default()
        },
        MediaSource {
            provider_gain_db: 1,
            morse: Some(rpt_advanced_core::media::MorseSource {
                text: "E".into(),
                speed_wpm: 20,
                frequency_hz: 800.0,
                level_db: -6,
            }),
            ..MediaSource::default()
        },
        MediaSource {
            tone: Some(rpt_advanced_core::media::ToneSource {
                sequence: "invalid".into(),
                level_db: -6,
            }),
            ..MediaSource::default()
        },
        MediaSource {
            morse: Some(rpt_advanced_core::media::MorseSource {
                text: "E".into(),
                speed_wpm: 0,
                frequency_hz: 800.0,
                level_db: -6,
            }),
            ..MediaSource::default()
        },
    ] {
        assert_eq!(
            session.register(source).err(),
            Some(MediaError::InvalidRequest)
        );
    }
    session
        .register(MediaSource {
            morse: Some(rpt_advanced_core::media::MorseSource {
                text: "E".into(),
                speed_wpm: 20,
                frequency_hz: 800.0,
                level_db: -6,
            }),
            ..MediaSource::default()
        })
        .unwrap();
    session.start().unwrap();
    assert_eq!(session.start().err(), Some(MediaError::InvalidRequest));
    assert_eq!(
        session
            .register(MediaSource {
                morse: Some(rpt_advanced_core::media::MorseSource {
                    text: "E".into(),
                    speed_wpm: 20,
                    frequency_hz: 800.0,
                    level_db: -6,
                }),
                ..MediaSource::default()
            })
            .err(),
        Some(MediaError::InvalidRequest)
    );
    session.stopping.store(true, Ordering::Release);
    assert_eq!(
        session
            .register(MediaSource {
                morse: Some(rpt_advanced_core::media::MorseSource {
                    text: "E".into(),
                    speed_wpm: 20,
                    frequency_hz: 800.0,
                    level_db: -6,
                }),
                ..MediaSource::default()
            })
            .err(),
        Some(MediaError::InvalidRequest)
    );
}

#[test]
fn dropping_a_reader_before_late_publication_releases_its_one_shot_ring() {
    for handled in [0, 1] {
        let (_session, mut job, mut reader) = registered_file_job(fixture(48_000, 8, 0.25));
        job.one_shot = true;
        reader.start();
        job.handled = handled;
        drop(reader);
        assert!(job.ready.is_abandoned());
        assert!(!job.control.abandoned.load(Ordering::Acquire));

        let (_producer, ring) = InboundRing::open(48_000, InboundPolicy::Media).unwrap();
        let consumer = segment(ring, 8);
        let progress = Arc::downgrade(&consumer.progress);
        job.control
            .consumer_outstanding
            .fetch_add(1, Ordering::AcqRel);
        assert!(job.ready.push((1, 0, consumer)).is_ok());

        assert!(
            one_shot_done(&job),
            "the released reader cannot acknowledge late PCM"
        );
        drop(job);
        assert!(progress.upgrade().is_none());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_file_setup_passes_the_original_read_only_file_without_a_provider() {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};

    let lifecycle = Lifecycle::new().unwrap();
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    let path = std::env::current_exe().unwrap();
    let expected = std::fs::metadata(&path).unwrap();
    let mut ticket = lifecycle
        .submit(lifecycle::Request {
            input: lifecycle::Input::OrdinaryFile(path),
            control,
            station: Arc::default(),
            generation: 1,
        })
        .unwrap();
    assert!(ticket.wait_for_unclaimed_stream(Duration::from_secs(5)));
    assert!(ticket.take_ready().unwrap());
    let Some(lifecycle::Opened::OrdinaryFile(file, _)) = ticket.stream.take() else {
        panic!("expected a regular file");
    };
    let actual = file.metadata().unwrap();
    let identity = (expected.dev(), expected.ino());
    assert_eq!((actual.dev(), actual.ino()), identity);
    // SAFETY: F_GETFL reads flags on the live descriptor without modifying it.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    assert_eq!(flags & libc::O_ACCMODE, libc::O_RDONLY);
    assert_ne!(flags & libc::O_NONBLOCK, 0);
}

#[cfg(target_os = "linux")]
#[test]
fn lifecycle_shutdown_waits_for_outstanding_file_retirement() {
    let lifecycle = Lifecycle::new().unwrap();
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    let ticket = lifecycle
        .submit(lifecycle::Request {
            input: lifecycle::Input::OrdinaryFile(std::env::current_exe().unwrap()),
            control,
            station: Arc::default(),
            generation: 1,
        })
        .unwrap();
    assert!(ticket.wait_for_unclaimed_stream(Duration::from_secs(5)));
    let (started, beginning) = std::sync::mpsc::channel();
    let (finished, end) = std::sync::mpsc::channel();
    let shutdown = thread::spawn(move || {
        started.send(()).unwrap();
        drop(lifecycle);
        finished.send(()).unwrap();
    });
    beginning.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        end.recv_timeout(Duration::from_millis(50)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    );
    drop(ticket);
    end.recv_timeout(Duration::from_secs(5)).unwrap();
    shutdown.join().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn scoped_file_and_upload_refusals_use_authored_tone_without_local_decoding() {
    use crate::fixture::station::{LOCAL, prepare};
    use rpt_advanced_core::{
        config::resources::candidate::ResourceKind,
        media::{SpeechSource, UploadedSound},
    };
    use serde_json::json;

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let profile = prepare(
        &[(LOCAL, "1000", json!({}))],
        &[(
            LOCAL,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    );
    let mut host = crate::host::tests::prewarm_station(profile);
    let current = Arc::clone(host.runtime.modular_configuration().unwrap());
    let owner = host
        .runtime
        .confirm_station_replacements_with_media(&current)
        .unwrap()
        .next()
        .unwrap()
        .clone();
    let file = fixture_context(fixture(48_000, 32, 0.25), true, false);
    let speech = fixture_context(fixture(48_000, 32, 0.25), false, true);
    let publisher = crate::media::speech_control::Publisher::default();
    let peer = crate::media::OrdinaryFilePeer {
        path: std::env::temp_dir().join(format!("absent-{}", uuid::Uuid::new_v4())),
        uid: rptadv_station_ipc::service_uid(),
        pid: i32::try_from(std::process::id()).unwrap(),
        source_rate: Default::default(),
    };
    let mut session = StationSession::new(LOCAL.into(), owner.generation(), file, speech)
        .unwrap()
        .with_ordinary_authority(Some(owner.clone()), 3000, publisher.client())
        .with_ordinary_file_peer(Some(peer));
    let selected = crate::media::speech_control::ConfirmedSet::capture(
        std::iter::once(&owner),
        Arc::clone(&current),
    )
    .unwrap();
    publisher.publish(Some(selected));
    session.start().unwrap();
    let mut retained = Vec::new();
    for uploaded in [false, true] {
        let mut source = composition_tone(500);
        if uploaded {
            source.upload = Some(UploadedSound::from_base64("ZkxhQ2ludmFsaWQgYXVkaW8=").unwrap());
        } else {
            source.file = Some(std::env::temp_dir());
        }
        // No voice ACK, so the next authored alternative must be the tone.
        source.speech = Some(SpeechSource {
            text: "fallback".into(),
            model: "voice.onnx".into(),
            speed_percent: 100,
            level_db: -6,
        });
        retained.push(source.clone());
        let mut reader = session.register_once(source).unwrap();
        reader.start();
        let samples = collect_samples(reader.as_mut(), &mut [0.0; 64]);
        assert!(samples.iter().any(|sample| *sample < -0.2));
    }
    for context in [&session.file, &session.speech] {
        // SAFETY: fixture_context owns this Fixture until the session drops.
        let native = unsafe { context.handle.cast::<Fixture>().as_ref() };
        assert_eq!(native.reads.load(Ordering::Acquire), 0);
    }

    // Retire the real station while requests still hold its route. Neither
    // transport failure nor a stale producer may turn these into a local tone.
    let route = session.ordinary.as_ref().unwrap();
    let control = Arc::new(JobControl::default());
    control.requested.store(2, Ordering::Release);
    let mut cx = std::task::Context::from_waker(Waker::noop());
    assert!(host.fixture_stop(20));
    let mut spoken = retained[0].clone();
    spoken.file = None;
    retained.push(spoken);
    for (generation, source) in retained.iter().map(|s| (2, s)).chain([(1, &retained[0])]) {
        let mut pcm = [0.0; STREAM_CHUNK];
        let mut open = std::pin::pin!(open_source(
            source,
            (&session.file, &session.speech),
            (&control, generation),
            &session.stopping,
            &session.lifecycle,
            &mut pcm,
            Some(route),
        ));
        assert!(matches!(open.as_mut().poll(&mut cx), Poll::Ready(None)));
    }
    let mut late = std::pin::pin!(route.open(
        retained[0].file.as_deref().unwrap(),
        &control,
        &session.stopping,
        2,
        &session.lifecycle,
    ));
    assert!(matches!(
        late.as_mut().poll(&mut cx),
        Poll::Ready(Err(MediaError::Cancelled))
    ));
}

#[test]
fn cancelled_file_open_settles_before_the_next_generation_opens() {
    let (session, job, mut reader) = registered_file_job(fixture(48_000, 8, 0.25));
    let open = |generation| {
        let mut ticket = session
            .lifecycle
            .submit(lifecycle::Request {
                input: lifecycle::Input::File(session.file.clone(), "test.wav".into()),
                control: job.control.clone(),
                station: session.stopping.clone(),
                generation,
            })
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match ticket.take_ready() {
                Ok(false) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "media setup timed out"
                    );
                    thread::sleep(Duration::from_millis(1));
                }
                result => return result,
            }
        }
    };

    reader.start();
    reader.cancel();
    assert_eq!(open(1), Err(MediaError::Cancelled));
    reader.start();
    assert_eq!(open(2), Ok(true));
}

#[test]
fn dropping_unclaimed_opened_media_releases_the_provider_without_a_reader() {
    let (session, job, mut reader) = registered_file_job(fixture(48_000, 8, 0.25));
    let baseline = Arc::strong_count(&session.file);
    reader.start();
    let ticket = session
        .lifecycle
        .submit(lifecycle::Request {
            input: lifecycle::Input::File(session.file.clone(), "test.wav".into()),
            control: job.control.clone(),
            station: session.stopping.clone(),
            generation: 1,
        })
        .unwrap();
    assert!(ticket.wait_for_unclaimed_stream(Duration::from_secs(5)));
    assert_eq!(Arc::strong_count(&session.file), baseline + 1);
    drop(ticket);
    session.lifecycle.drain_station(&session.stopping);
    assert_eq!(Arc::strong_count(&session.file), baseline);
}

#[test]
fn provider_eof_retires_its_handle_while_reader_tail_is_still_pending() {
    let gate = Arc::new(StreamingGate::default());
    gate.released.store(true, Ordering::Release);
    let mut file = fixture(48_000, 8, 0.25);
    file.streaming_gate = Some(gate.clone());
    let (session, mut job, mut reader) = registered_file_job(file);
    let baseline = Arc::strong_count(&session.file);
    let control = job.control.clone();
    reader.start();
    let mut task = Box::pin(produce(
        &mut job,
        1,
        (&session.file, &session.speech),
        &session.stopping,
        &session.lifecycle,
        InboundRing::open,
        #[cfg(target_os = "linux")]
        None,
    ));
    let mut cx = std::task::Context::from_waker(Waker::noop());
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !gate.exited.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
        assert!(task.as_mut().poll(&mut cx).is_pending());
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        gate.exited.load(Ordering::Acquire),
        "fixture must return EOF"
    );
    assert_eq!(control.consumer_outstanding.load(Ordering::Acquire), 1);
    assert_eq!(control.completed.load(Ordering::Acquire), 0);
    // No further producer polls or reader samples. The retirement lane can still finish.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while Arc::strong_count(&session.file) > baseline && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    let retired = Arc::strong_count(&session.file) == baseline;
    drop(task);
    drop(reader);
    session.lifecycle.drain_station(&session.stopping);
    assert!(
        retired,
        "provider retirement must finish before FIR padding can drain"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn prepared_prefix_copies_only_once_and_preserves_remaining_pcm() {
    let control = JobControl::default();
    control.requested.store(1, Ordering::Release);
    let stopping = AtomicBool::new(false);
    let cancellation = Cancellation {
        control: &control,
        stopping: &stopping,
        generation: 1,
    };

    let mut source = vec![0.25; STREAM_CHUNK];
    source.extend([0.5, -0.5]);
    let audio = PreparedAudio::new(48_000, source).unwrap();
    let mut first = [0.0; STREAM_CHUNK];
    let (mut stream, count) = prepared_prefix(audio, &mut first, None);
    assert_eq!(count, STREAM_CHUNK);
    assert_eq!(first, [0.25; STREAM_CHUNK]);
    let mut rest = [0.0; 4];
    assert_eq!(stream.read(&mut rest, &cancellation).await, Ok(2));
    assert_eq!(rest, [0.5, -0.5, 0.0, 0.0]);
    assert_eq!(stream.read(&mut rest, &cancellation).await, Ok(0));

    let audio = PreparedAudio::new(48_000, vec![0.125; 3]).unwrap();
    first.fill(0.0);
    let (mut stream, count) = prepared_prefix(audio, &mut first, None);
    assert_eq!(count, 3);
    assert_eq!(&first[..3], &[0.125; 3]);
    assert!(first[3..].iter().all(|sample| *sample == 0.0));
    assert_eq!(stream.read(&mut rest, &cancellation).await, Ok(0));
}

#[cfg(target_os = "linux")]
#[test]
fn cancelled_pending_ordinary_file_does_not_start_authored_fallback() {
    ordinary_grant_cancelled_before_publication(false, true);
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_file_cancelled_during_first_pcm_write_never_publishes() {
    ordinary_grant_cancelled_before_publication(false, false);
}

#[cfg(target_os = "linux")]
#[test]
fn prepared_upload_cancelled_during_first_pcm_write_never_publishes() {
    ordinary_grant_cancelled_before_publication(true, false);
}

#[cfg(target_os = "linux")]
fn ordinary_grant_cancelled_before_publication(uploaded: bool, pending: bool) {
    use crate::fixture::station::{LOCAL, prepare};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use rpt_advanced_core::{config::resources::candidate::ResourceKind, media::UploadedSound};
    use rptadv_media_ipc::{Audio, Channel, Input, PcmWriter, admit, reply};
    use serde_json::json;
    use std::os::unix::fs::MetadataExt;
    use tokio::{net::UnixListener, time::timeout};

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut host = crate::host::tests::prewarm_station(prepare(
        &[(LOCAL, "1000", json!({}))],
        &[(
            LOCAL,
            ResourceKind::Interface,
            "",
            json!({"audio":{"device_identifier":"usb"}}),
        )],
    ));
    let current = Arc::clone(host.runtime.modular_configuration().unwrap());
    let owner = host
        .runtime
        .confirm_station_replacements_with_media(&current)
        .unwrap()
        .next()
        .unwrap()
        .clone();
    let dir = std::env::temp_dir().join(format!("rpt-c-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir(&dir).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join("s"));
            let _ = std::fs::remove_file(self.0.join("source.wav"));
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    // SAFETY: geteuid reads the real fixture process identity.
    let uid = unsafe { libc::geteuid() };
    let pid = i32::try_from(std::process::id()).unwrap();
    let peer = crate::media::OrdinaryFilePeer {
        path: dir.join("s"),
        uid,
        pid,
        source_rate: Default::default(),
    };
    let listener = std::os::unix::net::UnixListener::bind(&peer.path).unwrap();
    listener.set_nonblocking(true).unwrap();

    let publisher = crate::media::speech_control::Publisher::default();
    let mut session = StationSession::new(
        LOCAL.into(),
        owner.generation(),
        fixture_context(fixture(48_000, 8, 0.25), true, false),
        context(None),
    )
    .unwrap()
    .with_ordinary_authority(Some(owner.clone()), 3000, publisher.client())
    .with_ordinary_file_peer(Some(peer));
    let path = dir.join("source.wav");
    let mut wave = Vec::from(*b"RIFF");
    wave.extend(996_u32.to_le_bytes());
    wave.extend(b"WAVEfmt ");
    wave.extend(16_u32.to_le_bytes());
    wave.extend(1_u16.to_le_bytes());
    wave.extend(1_u16.to_le_bytes());
    wave.extend(48_000_u32.to_le_bytes());
    wave.extend(96_000_u32.to_le_bytes());
    wave.extend(2_u16.to_le_bytes());
    wave.extend(16_u16.to_le_bytes());
    wave.extend(b"data");
    wave.extend(960_u32.to_le_bytes());
    for _ in 0..480 {
        wave.extend(8192_i16.to_le_bytes());
    }
    std::fs::write(&path, &wave).unwrap();
    let expected = std::fs::metadata(&path).unwrap();
    let mut source = composition_tone(500);
    if uploaded {
        source.upload = Some(UploadedSound::from_base64(&STANDARD.encode(&wave)).unwrap());
    } else {
        source.file = Some(path);
    }
    let mut reader = session.register(source).unwrap();
    let mut job = session.jobs.pop().unwrap();
    reader.start();
    let control = Arc::clone(&job.control);
    let expected_station = owner.port().uuid();
    let expected_catalog = owner.catalog_correlation().unwrap();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let listener = UnixListener::from_std(listener).unwrap();
        let serve = async {
            let (stream, _) = listener.accept().await.unwrap();
            let credentials = stream.peer_cred().unwrap();
            assert_eq!(credentials.uid(), uid);
            assert_eq!(credentials.pid(), Some(pid));
            let mut channel = Channel::negotiate(stream, uid).await.unwrap();
            let (grant, input) = admit(&mut channel, uuid::Uuid::new_v4()).await.unwrap();
            assert_eq!(grant.station, expected_station);
            assert_eq!(grant.catalog, expected_catalog);
            if uploaded {
                assert!(matches!(input, Input::File(_, true)));
                assert!(!grant.streaming());
                let audio = Audio::prepare(48_000, &[0.25; 480]).unwrap();
                reply(&mut channel, grant, "ready", Some(audio))
                    .await
                    .unwrap();
            } else {
                let Input::OrdinaryFile(file) = input else {
                    panic!("expected the authored regular file");
                };
                let observed = file.metadata().unwrap();
                assert_eq!(
                    (observed.dev(), observed.ino()),
                    (expected.dev(), expected.ino())
                );
                let admitted = PcmWriter::admit_ordinary(&mut channel, grant)
                    .await
                    .unwrap();
                if pending {
                    // Cancel while the valid grant is waiting for its first PCM.
                    control.cancelled.store(1, Ordering::Release);
                } else {
                    let mut output = admitted.start(48_000).await.unwrap();
                    output.write(&[0.25; 480]).await.unwrap();
                    // The producer may close the channel as soon as its first write is cancelled.
                    let _ = output.finish(true).await;
                }
            }
        };
        if !pending {
            crate::link::ring::tests::set_cancel_on_push(&control.cancelled, 1, 0, false);
        }
        let open: fn(
            u32,
            InboundPolicy,
        )
            -> Result<(InboundProducer, InboundConsumer), crate::link::ring::RingError> = if pending
        {
            InboundRing::open
        } else {
            crate::link::ring::tests::cancel_on_push_open
        };
        timeout(Duration::from_secs(5), async {
            let mut producer = Box::pin(produce(
                &mut job,
                1,
                (&session.file, &session.speech),
                &session.stopping,
                &session.lifecycle,
                open,
                session.ordinary.as_ref(),
            ));
            let drive = async {
                loop {
                    let visit = std::future::poll_fn(|cx| {
                        std::task::Poll::Ready(producer.as_mut().poll(cx))
                    })
                    .await;
                    if visit.is_ready() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            };
            tokio::join!(drive, serve);
        })
        .await
        .expect("cancelled authenticated fixture did not settle");
    });

    assert_eq!(control.cancelled.load(Ordering::Acquire), 1);
    assert_eq!(control.consumer_outstanding.load(Ordering::Acquire), 0);
    assert_eq!(control.failed.load(Ordering::Acquire), 0);
    assert_eq!(control.completed.load(Ordering::Acquire), 0);
    let mut output = [0.0; 64];
    assert_eq!(reader.render(&mut output), PcmRead::Pending);
    assert!(output.iter().all(|sample| *sample == 0.0));
    session.lifecycle.drain_station(&session.stopping);
    assert!(host.fixture_stop(20));
}

#[test]
fn finite_station_frame_requests_a_single_native_block_and_refills_only_its_suffix() {
    let (consumer, calls) = crate::link::ring::tests::chunked_reader();
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    let (_ready, ready_rx) = RingBuffer::new(1);
    let (retired, _retired_rx) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control,
        ready: ready_rx,
        retired,
        generation: 1,
        delay_remaining: 0,
        consumer: Some((1, segment(consumer, 1939))),
        morse_available: false,
        fallback_morse_pending: false,
    };
    let mut block = [0.0; 960];
    assert_eq!(reader.render(&mut block), PcmRead::Samples(960));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(block, [0.1; 960]);
    assert_eq!(reader.render(&mut block), PcmRead::Samples(81));
    assert_eq!(reader.render(&mut block[81..]), PcmRead::Samples(479));
    assert_eq!(reader.render(&mut block[560..]), PcmRead::Samples(400));
    assert_eq!(calls.load(Ordering::Relaxed), 4);
    assert_eq!(block[..81], [0.2; 81]);
    assert_eq!(block[81..560], [0.3; 479]);
    assert_eq!(block[560..], [0.4; 400]);
    block.fill(-1.0);
    assert_eq!(reader.render(&mut block[..19]), PcmRead::Samples(5));
    assert_eq!(block[..5], [0.5; 5]);
    assert_eq!(block[5..], [-1.0; 955]);
    assert_eq!(calls.load(Ordering::Relaxed), 5);
    assert_eq!(reader.render(&mut block[5..19]), PcmRead::Pending);
    assert_eq!(reader.render(&mut block[5..19]), PcmRead::Samples(14));
    assert_eq!(block[5..19], [0.6; 14]);
    assert_eq!(calls.load(Ordering::Relaxed), 7);
}

#[test]
fn reader_splits_long_output_without_losing_samples_at_period_boundaries() {
    let (mut producer, consumer) = InboundRing::open(48000, InboundPolicy::Media).unwrap();
    assert_eq!(producer.write(&[0.25; 4096]).unwrap(), 4096);
    assert_eq!(producer.write(&[0.25; 2048]).unwrap(), 2048);
    let delay = producer.output_delay_samples().unwrap();
    let control = Arc::new(JobControl::default());
    control.requested.store(1, Ordering::Release);
    control.completed.store(1, Ordering::Release);
    let (_ready, ready_rx) = RingBuffer::new(1);
    let (retired, _retired_rx) = RingBuffer::new(1);
    let mut reader = StreamReader {
        control,
        ready: ready_rx,
        retired,
        generation: 1,
        delay_remaining: delay,
        consumer: Some((1, segment(consumer, delay + 4800))),
        morse_available: false,
        fallback_morse_pending: false,
    };
    let mut output = [0.0; 4800];

    assert_eq!(reader.render(&mut output), PcmRead::Samples(4800));
    assert!(
        output.iter().all(|sample| (*sample - 0.25).abs() < 0.003),
        "delay={delay}"
    );
}

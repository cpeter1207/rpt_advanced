use super::*;
use crate::audio::{MorseSwitch, PcmRead, PcmStreamReader};
use crate::controller::MessagePreparation;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct TestStream {
    value: f32,
    morse: bool,
    drops: Arc<AtomicUsize>,
}

impl Drop for TestStream {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

impl PcmStreamReader for TestStream {
    fn render(&mut self, output: &mut [f32]) -> PcmRead {
        output.fill(if self.morse { -self.value } else { self.value });
        PcmRead::Samples(output.len())
    }
    fn select_morse_fallback(&mut self) -> MorseSwitch {
        self.morse = true;
        MorseSwitch::Selected
    }
}

fn prepared(value: f32, drops: &Arc<AtomicUsize>) -> PreparedMedia {
    PreparedMedia::new_stream(Box::new(TestStream {
        value,
        morse: false,
        drops: drops.clone(),
    }))
    .unwrap()
}

#[test]
fn composition_handoff_refreshes_attempt_and_keeps_receive_latched() {
    let mut control = MessagePreparation::new(7);
    let mut media = control.register(12).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let mut audio = [0.0];
    media.0.restart(false);
    assert_eq!(media.0.render(false, &mut audio), 0);
    let first = control.take_request().unwrap();
    assert_eq!(first.content_index, Some(12));
    assert_eq!(first.attempt.generation, 7);
    assert!(control.take_request().is_none());
    // Receive can end before control finishes; this attempt must still use Morse.
    assert_eq!(media.0.render(true, &mut audio), 0);
    assert!(
        control
            .complete(first.attempt, Ok(prepared(0.25, &drops)))
            .is_ok()
    );
    assert_eq!(media.0.render(false, &mut audio), 1);
    assert_eq!(audio, [-0.25]);
    media.0.restart(false);
    assert_eq!(media.0.render(false, &mut audio), 0);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    let second = control.take_request().unwrap();
    assert_ne!(first.attempt, second.attempt);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert!(
        control
            .complete(second.attempt, Ok(prepared(0.5, &drops)))
            .is_ok()
    );
    assert_eq!(media.0.render(false, &mut audio), 1);
    assert_eq!(audio, [0.5]);
}

#[test]
fn composition_handoff_reclaims_stale_results_and_completes_failures() {
    let mut control = MessagePreparation::new(9);
    let mut media = control.register(0).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let mut audio = [0.0];
    media.0.render(false, &mut audio);
    let first = control.take_request().unwrap();
    media.0.restart(false);
    media.0.render(false, &mut audio);
    assert!(control.take_request().is_none());
    assert!(
        control
            .complete(first.attempt, Ok(prepared(0.5, &drops)))
            .is_ok()
    );
    assert_eq!(media.0.render(false, &mut audio), 0);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    let second = control.take_request().unwrap();
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert!(
        control
            .complete(second.attempt, Err(ControllerError))
            .is_ok()
    );
    assert_eq!(media.0.render(false, &mut audio), 0);
    assert_eq!(media.0.outcome(), crate::audio::PlaybackOutcome::Failed);
    let rejected = control.complete(first.attempt, Ok(prepared(1.0, &drops)));
    assert!(rejected.is_err());
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    drop(rejected);
    assert_eq!(drops.load(Ordering::Relaxed), 2);
}

#[test]
fn composition_handoff_cancellation_never_reclaims_on_audio() {
    let mut control = MessagePreparation::new(4);
    let mut media = control.register(0).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let mut audio = [0.0];
    media.0.render(false, &mut audio);
    let request = control.take_request().unwrap();
    assert!(
        control
            .complete(request.attempt, Ok(prepared(0.5, &drops)))
            .is_ok()
    );
    media.0.render(false, &mut audio);
    let mut stream = media.0.take_stream().unwrap();
    stream.cancel();
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    assert!(control.take_request().is_none());
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn composition_handoff_one_shot_ports_are_reclaimed_with_their_reader() {
    let mut control = MessagePreparation::new(1);
    for _ in 0..8 {
        let media = control.register(0).unwrap();
        drop(media);
        assert!(control.take_request().is_none());
        assert!(control.ports.is_empty());
    }
}

#[test]
fn composition_tail_rewind_retains_attempt_values_and_morse() {
    let mut control = MessagePreparation::new(2);
    let mut media = control.register(0).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let mut audio = [0.0];
    media.0.render(false, &mut audio);
    let request = control.take_request().unwrap();
    assert!(
        control
            .complete(request.attempt, Ok(prepared(0.25, &drops)))
            .is_ok()
    );
    assert_eq!(media.0.render(true, &mut audio), 1);
    media.0.rewind();
    assert_eq!(media.0.render(false, &mut audio), 1);
    assert_eq!(audio, [-0.25]);
    assert!(
        control.take_request().is_none(),
        "ID preemption is not a new value snapshot"
    );
    assert_eq!(drops.load(Ordering::Relaxed), 0);
}

#[test]
fn composition_handoff_stale_failure_cannot_fail_a_new_attempt() {
    let mut control = MessagePreparation::new(5);
    let mut media = control.register(0).unwrap().0.take_stream().unwrap();
    media.rewind();
    assert_eq!(media.render(&mut [0.0]), PcmRead::Pending);
    media.start();
    let old = control.take_request().unwrap();
    media.cancel();
    assert!(control.complete(old.attempt, Err(ControllerError)).is_ok());
    assert_eq!(media.render(&mut [0.0]), PcmRead::Pending);
    media.start();
    let current = control.take_request().unwrap();
    assert_ne!(old.attempt, current.attempt);
    assert!(
        control
            .complete(current.attempt, Err(ControllerError))
            .is_ok()
    );
    assert_eq!(media.select_morse_fallback(), MorseSwitch::Unavailable);
    assert_eq!(media.render(&mut [0.0]), PcmRead::Failed);
}

#[test]
fn zero_sample_clock_reads_publish_no_audio_or_extra_request_until_the_owner_needs_one() {
    struct EmptyRead(PcmRead);
    impl PcmStreamReader for EmptyRead {
        fn render(&mut self, _: &mut [f32]) -> PcmRead {
            self.0
        }
    }
    for read in [PcmRead::Samples(0), PcmRead::FinalSamples(0)] {
        let mut control = MessagePreparation::new(1);
        let mut stream = control.register_clock();
        control.update_clock(59);
        stream.start();
        let first = control.take_request().unwrap();
        let empty = PreparedMedia::new_stream(Box::new(EmptyRead(read))).unwrap();
        assert!(control.complete(first.attempt, Ok(empty)).is_ok());
        let mut audio = [0.0; 2];
        assert_eq!(stream.render(&mut audio), read);
        assert_eq!(audio, [0.0; 2]);
        assert!(control.take_request().is_none());
        control.update_clock(60);
        if read == PcmRead::FinalSamples(0) {
            // A terminal producer is cancelled without a second read.
            stream.cancel();
            assert!(control.take_request().is_none());
        } else {
            assert_eq!(stream.render(&mut audio), PcmRead::Pending);
            let next = control.take_request().unwrap();
            assert_ne!(first.attempt, next.attempt);
            let drops = Arc::new(AtomicUsize::new(0));
            assert!(
                control
                    .complete(next.attempt, Ok(prepared(0.5, &drops)))
                    .is_ok()
            );
            assert_eq!(stream.render(&mut audio), PcmRead::Samples(2));
            assert_eq!(audio, [0.5; 2]);
        }
    }
}

#[test]
fn a_buffered_clock_restarts_before_its_first_frame_and_finishes_afterwards() {
    use crate::controller::{ControllerSettings, CourtesySettings, NodeController};
    let (_node, mut control) = NodeController::new(
        ControllerSettings::default(),
        vec![],
        vec![],
        CourtesySettings::default(),
    )
    .unwrap();
    control.update_message_clock(0);
    assert!(control.prepare_clock().is_err());
    assert!(control.take_message_request().is_none());
    control.set_message_preparation(MessagePreparation::new(1));
    let dropped = Arc::new(AtomicUsize::new(0));
    let mut stream = control.prepare_clock().unwrap();
    control.update_message_clock(45);
    stream.start();
    let old = control.take_message_request().unwrap();
    assert_eq!(old.content_index, None);
    assert!(
        control
            .complete_message(old.attempt, Ok(prepared(0.25, &dropped)))
            .is_ok()
    );

    control.update_message_clock(60);
    let mut audio = [0.0];
    assert_eq!(stream.render(&mut audio), PcmRead::Pending);
    let current = control.take_message_request().unwrap();
    assert_ne!(old.attempt, current.attempt);
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
    assert!(
        control
            .complete_message(current.attempt, Ok(prepared(0.5, &dropped)))
            .is_ok()
    );
    assert_eq!(stream.render(&mut audio), PcmRead::Samples(1));
    assert_eq!(audio, [0.5]);

    control.update_message_clock(120);
    assert_eq!(stream.render(&mut audio), PcmRead::Samples(1));
    assert_eq!(audio, [0.5]);
    assert!(control.take_message_request().is_none());
}

#[test]
fn clock_audio_crossing_the_minute_during_its_first_read_is_silenced_and_reprepared() {
    struct CrossingMinute(Arc<AtomicI64>);
    impl PcmStreamReader for CrossingMinute {
        fn render(&mut self, samples: &mut [f32]) -> PcmRead {
            samples.fill(0.75);
            // Publish the next wall minute between producing PCM and handing it to the caller.
            self.0.fetch_add(1, Ordering::Release);
            PcmRead::Samples(samples.len())
        }
    }

    let mut control = MessagePreparation::new(1);
    let mut clock = control.register_clock();
    control.update_clock(59);
    clock.start();
    let old = control.take_request().unwrap();
    let crossing =
        PreparedMedia::new_stream(Box::new(CrossingMinute(control.wall_minute.clone()))).unwrap();
    assert!(control.complete(old.attempt, Ok(crossing)).is_ok());

    let mut audio = [-1.0; 2];
    assert_eq!(clock.render(&mut audio), PcmRead::Pending);
    assert_eq!(audio, [0.0; 2]);
    let new = control.take_request().unwrap();
    assert_ne!(new.attempt, old.attempt);
    let drops = Arc::new(AtomicUsize::new(0));
    assert!(
        control
            .complete(new.attempt, Ok(prepared(0.5, &drops)))
            .is_ok()
    );
    assert_eq!(clock.render(&mut audio), PcmRead::Samples(2));
    assert_eq!(audio, [0.5; 2]);
}

#[test]
fn clock_morse_fallback_uses_the_current_minute_before_its_first_sample() {
    let mut control = MessagePreparation::new(1);
    let drops = Arc::new(AtomicUsize::new(0));
    let mut clock = control.register_clock();
    control.update_clock(59);
    clock.start();
    let old = control.take_request().unwrap();
    assert!(
        control
            .complete(old.attempt, Ok(prepared(0.25, &drops)))
            .is_ok()
    );

    control.update_clock(60);
    assert_eq!(clock.select_morse_fallback(), MorseSwitch::Pending);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    let new = control.take_request().unwrap();
    assert_ne!(new.attempt, old.attempt);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert!(
        control
            .complete(new.attempt, Ok(prepared(0.5, &drops)))
            .is_ok()
    );
    assert_eq!(clock.select_morse_fallback(), MorseSwitch::Selected);
    let mut audio = [0.0; 2];
    assert_eq!(clock.render(&mut audio), PcmRead::Samples(2));
    assert_eq!(audio, [-0.5; 2]);
}

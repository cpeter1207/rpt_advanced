//! Local-receiver tap for one generation-owned private voice session.
use crate::audio::{AudioSpan, LinkAudioConsumer, LinkAudioProducer, LinkAudioQueue};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

const STATE: u64 = 7;
const ARMED: u64 = 1;
const RECORDING: u64 = 2;
const ENDED: u64 = 3;
const LOST: u64 = 4;

/// A complete private recording leaves the real-time callback as native mono PCM.
pub enum VoiceCaptureProgress {
    /// The receiver has not completed its first recorded key-up.
    Pending,
    /// One real local unkey ended the recording.
    Complete,
    /// Delivery fell behind and could not retain the complete recording.
    Failed,
}

pub(super) struct Writer {
    private: Arc<AtomicBool>,
    mode: Arc<AtomicU64>,
    pcm: LinkAudioProducer,
}

pub(super) struct Reader {
    private: Arc<AtomicBool>,
    mode: Arc<AtomicU64>,
    pcm: LinkAudioConsumer,
}

pub(super) fn channel() -> (Writer, Reader) {
    let private = Arc::new(AtomicBool::new(false));
    let mode = Arc::new(AtomicU64::new(0));
    let (writer, reader) = LinkAudioQueue::new(48_000, 256)
        .expect("nonzero capacity")
        .into_endpoints();
    (
        Writer {
            private: private.clone(),
            mode: mode.clone(),
            pcm: writer,
        },
        Reader {
            private,
            mode,
            pcm: reader,
        },
    )
}

impl Writer {
    pub(super) fn suppress_public_rx(&mut self, keyed: bool, samples: &[f32]) -> bool {
        if !self.private.load(Ordering::Acquire) {
            return false;
        }
        let mode = self.mode.load(Ordering::Acquire);
        let generation = mode & !STATE;
        let desired = match (mode & STATE, keyed) {
            (ARMED | RECORDING, true) => {
                if self.pcm.write(
                    AudioSpan {
                        generation,
                        burst: 0,
                        source_start: 0,
                        stream: 0,
                        born_ns: None,
                    },
                    samples,
                ) != 0
                {
                    LOST
                } else {
                    RECORDING
                }
            }
            (RECORDING, false) => ENDED,
            _ => return true,
        };
        let _ = self.mode.compare_exchange(
            mode,
            generation | desired,
            Ordering::Release,
            Ordering::Relaxed,
        );
        true
    }
}

impl Reader {
    pub(super) fn isolate(&self, active: bool) {
        if !active {
            self.mode.fetch_and(!STATE, Ordering::Release);
        }
        self.private.store(active, Ordering::Release);
    }

    pub(super) fn start(&mut self) {
        let last = self.mode.load(Ordering::Relaxed);
        self.mode.store(
            (last & !STATE).wrapping_add(STATE + 1) | ARMED,
            Ordering::Release,
        );
    }

    pub(super) fn stop(&self) {
        self.mode.fetch_and(!STATE, Ordering::Release);
    }

    pub(super) fn drain(&mut self, output: &mut Vec<f32>, maximum: usize) -> VoiceCaptureProgress {
        // Observe the terminal release before draining its final published span.
        let mode = self.mode.load(Ordering::Acquire);
        let mut scratch = [0.0; 960];
        let mut exhausted = false;
        while let Some(span) = self.pcm.read_span(&mut scratch) {
            if span.span.generation == mode & !STATE {
                if span.frames > maximum.saturating_sub(output.len()) {
                    exhausted = true;
                } else {
                    output.extend_from_slice(&scratch[..span.frames]);
                }
            }
        }
        if exhausted || mode & STATE == LOST {
            self.stop();
            return VoiceCaptureProgress::Failed;
        }
        if mode & STATE == ENDED {
            self.stop();
            VoiceCaptureProgress::Complete
        } else {
            VoiceCaptureProgress::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_capture_records_only_the_first_local_receiver_burst() {
        let (mut audio, mut control) = channel();
        assert!(!audio.suppress_public_rx(true, &[0.9]));
        control.isolate(true);
        assert!(audio.suppress_public_rx(true, &[0.8]));
        control.start();
        assert!(audio.suppress_public_rx(false, &[]));
        assert!(audio.suppress_public_rx(true, &[0.1, 0.2]));
        assert!(audio.suppress_public_rx(false, &[]));
        assert!(audio.suppress_public_rx(true, &[0.7]));
        let mut samples = Vec::new();
        assert!(matches!(
            control.drain(&mut samples, 8),
            VoiceCaptureProgress::Complete
        ));
        assert_eq!(samples, [0.1, 0.2]);
        control.isolate(false);
        assert!(!audio.suppress_public_rx(true, &[0.9]));
    }

    #[test]
    fn restarting_receiver_capture_excludes_unread_audio_from_the_stopped_recording() {
        use crate::controller::{ControllerSettings, CourtesySettings, NodeController};
        let (mut receiver, mut control) = NodeController::new(
            ControllerSettings::default(),
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();
        control.set_voice_isolation(true);
        control.start_voice_capture();
        assert!(!receiver.public_qualified_rx(true, &[0.25, 0.5]));
        control.stop_voice_capture();
        assert!(!receiver.public_qualified_rx(false, &[]));

        control.start_voice_capture();
        assert!(!receiver.public_qualified_rx(true, &[-0.25, -0.5]));
        assert!(!receiver.public_qualified_rx(false, &[]));
        let mut samples = Vec::new();
        assert!(matches!(
            control.read_voice_capture(&mut samples, 2),
            VoiceCaptureProgress::Complete
        ));
        assert_eq!(samples, [-0.25, -0.5]);
        control.set_voice_isolation(false);
        assert!(receiver.public_qualified_rx(true, &[0.75]));
    }

    #[test]
    fn incomplete_receiver_recordings_fail_and_the_next_burst_can_be_captured() {
        // Each callback contributes 20 ms of mono PCM at the station's 48 kHz sample rate.
        let frame = [0.25; 960];
        for (frames, recording_limit) in [(2, 960), (100, 96_000)] {
            let (mut audio, mut control) = channel();
            control.isolate(true);
            control.start();
            for _ in 0..frames {
                assert!(audio.suppress_public_rx(true, &frame));
            }
            assert!(audio.suppress_public_rx(false, &[]));
            let mut samples = Vec::new();
            assert!(matches!(
                control.drain(&mut samples, recording_limit),
                VoiceCaptureProgress::Failed
            ));

            control.start();
            assert!(audio.suppress_public_rx(true, &[-0.5]));
            assert!(audio.suppress_public_rx(false, &[]));
            samples.clear();
            assert!(matches!(
                control.drain(&mut samples, 1),
                VoiceCaptureProgress::Complete
            ));
            assert_eq!(samples, [-0.5]);
        }
    }
}

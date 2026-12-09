//! Detect caller digits on the native call owner and retain accepted-prefix authority.
use super::super::{
    private_radio::Radio,
    session::source::{Decoded, SourceIngress},
};
use crate::{
    Error,
    services::{PhoneDigits, phone_media::Input},
};
use rtrb::Producer;
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use zeroize::Zeroize;

pub(crate) struct Digit {
    pub(crate) symbol: char,
    pub(crate) received: u64,
    pub(crate) revision: u64,
}

pub(super) struct Receive {
    ingress: SourceIngress,
    mode: PhoneDigits,
    scratch: [f32; 4096],
    digits: Producer<Digit>,
    revision: Cell<Option<u64>>,
    released: Arc<AtomicU64>,
}

fn advance(revision: &Cell<Option<u64>>) -> Result<u64, Error> {
    let next = revision.get().and_then(|v| v.checked_add(1));
    revision.set(next);
    next.ok_or(Error::Admission)
}

impl Receive {
    pub(super) fn new(
        rate: u32,
        mode: PhoneDigits,
        digits: Producer<Digit>,
        released: Arc<AtomicU64>,
    ) -> Result<Self, Error> {
        Ok(Self {
            ingress: SourceIngress::phone(rate)?,
            mode,
            scratch: [0.; 4096],
            digits,
            revision: Cell::new(Some(0)),
            released,
        })
    }

    pub(super) fn input(
        &mut self,
        input: Input<'_>,
        mut radio: Option<&mut Radio>,
        now: u64,
        receipt: u64,
        received: u64,
    ) -> Result<usize, Error> {
        let in_band = self.mode == PhoneDigits::InBand;
        let revision = &self.revision;
        let digits = &mut self.digits;
        let available = digits.slots();
        let failure = Cell::new(false);
        let mut emit = |symbol| {
            let result = advance(revision).and_then(|revision| {
                digits
                    .push(Digit {
                        symbol,
                        revision,
                        received,
                    })
                    .map_err(|_| Error::Allocation)
            });
            #[cfg(test)]
            if result.is_ok() && crate::fixture::WATCH_PHONE_PCM.load(Ordering::Relaxed) {
                crate::fixture::PHONE_COMMAND_DIGITS.fetch_add(1, Ordering::Relaxed);
            }
            if result.is_err() {
                failure.set(true);
            }
        };
        let mut completed = |symbol| {
            if in_band {
                emit(symbol);
            }
        };
        let credit = match input {
            Input::Digit(symbol) => {
                #[cfg(test)]
                if crate::fixture::WATCH_PHONE_PCM.load(Ordering::Relaxed) {
                    crate::fixture::PHONE_EVENT_DIGITS.fetch_add(1, Ordering::Relaxed);
                }
                // Some providers still report native events on a PCM-only route.
                // Their receipt earns credit but cannot dispatch an extra command.
                if in_band {
                    return Ok(1);
                }
                if available == 0 {
                    return Ok(0);
                }
                emit(symbol);
                self.ingress.hold();
                if let Some(radio) = radio {
                    radio.control(true, None);
                }
                1
            }
            Input::Audio {
                start,
                pcm,
                born_ns,
                concealed,
            } => {
                #[cfg(test)]
                if !concealed
                    && born_ns.is_some()
                    && crate::fixture::WATCH_PHONE_PCM.load(Ordering::Relaxed)
                {
                    crate::fixture::PHONE_WIRE_ORIGINAL.fetch_add(
                        pcm.iter().filter(|v| v.abs() > 0.02).count(),
                        Ordering::Relaxed,
                    );
                }
                let count = self.ingress.limit(pcm.len());
                if count == 0 || (in_band && available < self.ingress.digit_capacity(count)) {
                    return Ok(0);
                }
                let pcm = &pcm[..count];
                let analyzed = self.ingress.prepare(
                    radio
                        .as_ref()
                        .map(|route| -> &rpt_advanced_core::link::PeerSignals {
                            route.incoming.signals()
                        }),
                    &mut self.scratch,
                    &Decoded {
                        start,
                        pcm,
                        epoch: receipt,
                        concealed,
                    },
                    &mut completed,
                    || {
                        if in_band && advance(revision).is_err() {
                            failure.set(true);
                        }
                    },
                );
                // The provider retains raw retries. Only mute/cursor metadata crosses this read.
                self.scratch[..count].zeroize();
                analyzed?;
                let accepted = if let Some(radio) = radio {
                    radio.control(self.ingress.muted(), self.ingress.earliest_mute());
                    radio.input(
                        Input::Audio {
                            start,
                            pcm,
                            born_ns,
                            concealed,
                        },
                        now,
                        receipt,
                    )?
                } else {
                    count
                };
                self.ingress.accepted(accepted)?;
                accepted
            }
            Input::Gap { .. } | Input::Discontinuity => {
                if in_band && available == 0 {
                    return Ok(0);
                }
                if matches!(input, Input::Discontinuity) {
                    self.ingress.abandon(&mut completed)?;
                } else {
                    self.ingress.discontinuity(&mut completed)?;
                }
                if let Some(radio) = radio.as_mut() {
                    radio.control(self.ingress.muted(), None);
                    radio.input(input, now, receipt)?
                } else if let Input::Gap { count, .. } = input {
                    count as usize
                } else {
                    1
                }
            }
            Input::Adaptation { .. } => {
                if let Some(radio) = radio {
                    radio.input(input, now, receipt)?
                } else {
                    1
                }
            }
        };
        if failure.get() {
            Err(Error::Allocation)
        } else {
            Ok(credit)
        }
    }

    pub(super) fn revision(&self) -> Option<u64> {
        self.revision.get()
    }

    pub(super) fn settle(&mut self, radio: Option<&mut Radio>) {
        if Some(self.released.load(Ordering::Acquire)) == self.revision.get()
            && self.ingress.release()
        {
            if let Some(radio) = radio {
                radio.control(false, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caller_tone_uses_only_the_negotiated_digit_source_across_a_media_gap() {
        let tone = crate::link::session::tests::five_tone(640);
        for mode in [PhoneDigits::InBand, PhoneDigits::Events] {
            let (queue, mut pending) = rtrb::RingBuffer::new(1);
            let released = Arc::new(AtomicU64::new(0));
            let mut receive = Receive::new(8000, mode, queue, Arc::clone(&released)).unwrap();
            for (i, pcm) in tone.chunks_exact(64).enumerate() {
                let received = i as u64 * 8;
                let audio = Input::Audio {
                    start: i as u64 * 64,
                    pcm,
                    born_ns: None,
                    concealed: false,
                };
                assert_eq!(
                    receive.input(audio, None, received * 1_000_000, 0, received),
                    Ok(64)
                );
            }
            assert!(receive.ingress.muted());
            receive.settle(None);
            assert!(receive.ingress.muted(), "the pending tone must stay muted");
            let gap = |start| Input::Gap { start, count: 160 };
            assert_eq!(receive.input(gap(640), None, 80_000_000, 0, 80), Ok(160));
            assert_eq!(
                receive.input(Input::Digit('5'), None, 81_000_000, 0, 81),
                Ok(1)
            );

            // A full digit queue stalls only the route that can emit a digit on a gap.
            let in_band = mode == PhoneDigits::InBand;
            assert_eq!(
                receive.input(gap(800), None, 100_000_000, 0, 100),
                Ok(if in_band { 0 } else { 160 })
            );
            let event = pending.pop().unwrap();
            assert_eq!(event.symbol, '5');
            assert_eq!(event.received, if in_band { 80 } else { 81 });
            assert_eq!(receive.revision(), Some(event.revision));
            if in_band {
                assert_eq!(receive.input(gap(800), None, 101_000_000, 0, 101), Ok(160));
            }
            assert!(pending.pop().is_err());
            released.store(event.revision, Ordering::Release);
            receive.settle(None);
            assert!(!receive.ingress.muted());
        }
    }

    #[test]
    fn an_exhausted_caller_digit_revision_cannot_publish_a_wrapped_command() {
        for mode in [PhoneDigits::Events, PhoneDigits::InBand] {
            let (queue, mut pending) = rtrb::RingBuffer::new(16);
            let released = Arc::new(AtomicU64::new(u64::MAX));
            let mut receive = Receive::new(8_000, mode, queue, released).unwrap();
            receive.revision.set(Some(u64::MAX));
            let tone = crate::link::session::tests::five_tone(640);
            let input = if mode == PhoneDigits::InBand {
                Input::Audio {
                    start: 0,
                    pcm: &tone,
                    born_ns: None,
                    concealed: false,
                }
            } else {
                Input::Digit('5')
            };
            assert_eq!(receive.input(input, None, 0, 0, 0), Err(Error::Allocation));
            assert_eq!(receive.revision(), None);
            assert!(pending.pop().is_err());
            receive.settle(None);
            assert!(receive.ingress.muted());
        }
    }

    fn check_tone_handoff(rate: u32) {
        // Four complete detector intervals for each tone keep the transition
        // independent of the caller's 8 ms PCM partitions.
        let frames = rate * 51 / 1_000;
        let tone = |row: f32| {
            (0..frames)
                .map(|sample| {
                    let phase = sample as f32 * std::f32::consts::TAU / rate as f32;
                    0.25 * ((phase * row).sin() + (phase * 1336.0).sin())
                })
                .collect::<Vec<_>>()
        };
        let (queue, mut pending) = rtrb::RingBuffer::new(16);
        let released = Arc::new(AtomicU64::new(0));
        let mut receive =
            Receive::new(rate, PhoneDigits::InBand, queue, Arc::clone(&released)).unwrap();
        for (start, row, received, revision) in [(0, 770.0, 0, 1), (frames, 697.0, 51, 3)] {
            let pcm = tone(row);
            let input = Input::Audio {
                start: u64::from(start),
                pcm: &pcm,
                born_ns: None,
                concealed: false,
            };
            assert_eq!(
                receive.input(input, None, received * 1_000_000, 0, received),
                Ok(pcm.len())
            );
            assert_eq!(receive.revision(), Some(revision));
            assert!(receive.ingress.muted());
        }

        // Qualifying the second tone completes the first, but the release of
        // that delivered digit must not unmute the replacement tone's tail.
        let first = pending.pop().unwrap();
        assert_eq!((first.symbol, first.revision, first.received), ('5', 2, 51));
        assert!(pending.pop().is_err());
        released.store(first.revision, Ordering::Release);
        receive.settle(None);
        assert!(receive.ingress.muted());

        let gap = Input::Gap {
            start: u64::from(2 * frames),
            count: rate / 50,
        };
        assert_eq!(
            receive.input(gap, None, 102_000_000, 0, 102),
            Ok((rate / 50) as usize)
        );
        let second = pending.pop().unwrap();
        assert_eq!(
            (second.symbol, second.revision, second.received),
            ('2', 4, 102)
        );
        assert!(pending.pop().is_err());
        released.store(second.revision, Ordering::Release);
        receive.settle(None);
        assert!(!receive.ingress.muted());
    }

    #[test]
    fn contiguous_phone_tone_handoff_keeps_the_replacement_muted_until_completion() {
        for rate in [8000, 48000] {
            check_tone_handoff(rate);
        }
    }

    #[test]
    fn negotiated_wideband_pcm_keeps_the_same_phone_tone_handoff() {
        check_tone_handoff(16_000);
    }

    #[test]
    fn telephone_events_wait_for_control_credit_and_settle_the_exact_revision() {
        let (queue, mut pending) = rtrb::RingBuffer::new(1);
        let released = Arc::new(AtomicU64::new(0));
        let mut receive = Receive::new(8000, PhoneDigits::Events, queue, released.clone()).unwrap();

        assert_eq!(receive.input(Input::Digit('7'), None, 12, 1, 10), Ok(1));
        assert_eq!(receive.revision(), Some(1));
        assert!(receive.ingress.muted());
        receive.settle(None);
        assert!(receive.ingress.muted());

        assert_eq!(receive.input(Input::Digit('#'), None, 22, 2, 20), Ok(0));
        assert_eq!(receive.revision(), Some(1));
        let event = pending.pop().unwrap();
        assert_eq!((event.symbol, event.revision, event.received), ('7', 1, 10));
        assert_eq!(receive.input(Input::Digit('#'), None, 23, 2, 20), Ok(1));
        let event = pending.pop().unwrap();
        assert_eq!((event.symbol, event.revision, event.received), ('#', 2, 20));

        released.store(1, Ordering::Release);
        receive.settle(None);
        assert!(receive.ingress.muted());
        released.store(2, Ordering::Release);
        receive.settle(None);
        assert!(!receive.ingress.muted());
    }

    #[test]
    fn concealed_phone_audio_retries_after_a_command_without_rekeying() {
        use crate::link::ring::{InboundPolicy, InboundRing};
        use rpt_advanced_core::{
            audio::LinkAudioQueue,
            config::resources::profiles::{PhoneLatencyTiming, PhoneVadSettings, VadMode},
            link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource},
        };
        use std::sync::atomic::AtomicBool;

        fn pcm(samples: &[f32], start: u64, born: u64, concealed: bool) -> Input<'_> {
            Input::Audio {
                start,
                pcm: samples,
                born_ns: Some(born),
                concealed,
            }
        }
        fn turn(receive: &mut Receive, radio: &mut Radio, input: Input<'_>, now: u64) -> usize {
            let receipt = radio.begin(now);
            receive
                .input(input, Some(radio), now, receipt, now / 1_000_000)
                .unwrap()
        }
        let keyed = |radio: &Radio| {
            radio
                .incoming
                .signals()
                .output_radio_keyed(radio.incoming.epoch())
        };

        let source = PhoneSource::new(
            PhoneAccountId::new("native-account").unwrap(),
            3,
            PhoneCallId::new([7; 16]).unwrap(),
            5,
            9,
        )
        .unwrap();
        let activity = Arc::new(PeerSignals::for_phone(source));
        assert!(activity.authenticate_phone());
        let (writer, mut reader) =
            InboundRing::redirected(8000, InboundPolicy::Phone, &activity.reply_target()).unwrap();
        let (_, egress) = LinkAudioQueue::new(960, 2).unwrap().into_endpoints();
        let mut radio = Radio::new(
            writer,
            egress,
            activity,
            PhoneVadSettings {
                enabled: false,
                mode: VadMode::Continuous,
                hang_ms: 100,
            },
            PhoneLatencyTiming {
                target_latency_ms: 250,
                maximum_latency_ms: 500,
            },
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
        radio.activate();
        let (queue, mut pending) = rtrb::RingBuffer::new(1);
        let released = Arc::new(AtomicU64::new(0));
        let mut receive = Receive::new(8000, PhoneDigits::Events, queue, released.clone()).unwrap();

        let start_ns = 1_000_000_000;
        let original = [0.125; 240];
        for packet in 0..10 {
            let born = start_ns + packet * 30_000_000;
            let cursor = packet * 240;
            let front = pcm(&original, cursor, born, false);
            assert_eq!(turn(&mut receive, &mut radio, front, born), 160);
            let tail = pcm(&original[160..], cursor + 160, born, false);
            assert_eq!(turn(&mut receive, &mut radio, tail, born), 80);
        }
        assert!(keyed(&radio));
        let now = start_ns + 300_000_000;
        let last_birth = now - 30_000_000;
        assert_eq!(turn(&mut receive, &mut radio, Input::Digit('#'), now), 1);
        assert!(!keyed(&radio));
        let event = pending.pop().unwrap();
        assert_eq!(event.symbol, '#');
        released.store(event.revision, Ordering::Release);
        receive.settle(Some(&mut radio));
        assert!(!radio.incoming.signals().dtmf_muted());

        // A lost 30 ms iLBC frame carries the last original's birth. The provider
        // retains the uncredited suffix while the station ring catches up.
        let concealed = [0.0625; 240];
        let loss =
            |offset: usize| pcm(&concealed[offset..], 2400 + offset as u64, last_birth, true);
        assert_eq!(turn(&mut receive, &mut radio, loss(0), now), 0);
        assert!(reader.render(&mut [0.0; 4096]).unwrap() > 0);
        assert_eq!(
            turn(&mut receive, &mut radio, loss(0), now + 1_000_000),
            160
        );
        assert!(!keyed(&radio));
        assert_eq!(
            turn(&mut receive, &mut radio, loss(160), now + 2_000_000),
            80
        );
        assert!(!keyed(&radio));

        // A native jitter cut compresses the wire timeline. The next original
        // starts at the same emitted cursor, without a synthetic gap or key.
        let queued = reader.observe().unwrap().available_samples;
        let cut = Input::Adaptation {
            start: 2640,
            count: 160,
        };
        assert_eq!(turn(&mut receive, &mut radio, cut, now + 3_000_000), 1);
        assert_eq!(reader.observe().unwrap().available_samples, queued);
        assert!(!keyed(&radio));

        let next = now + 30_000_000;
        assert_eq!(
            turn(
                &mut receive,
                &mut radio,
                pcm(&original, 2640, next, false),
                next
            ),
            160
        );
        assert!(keyed(&radio));
        assert!(pending.pop().is_err());
    }

    #[test]
    fn pcm_only_caller_retries_unanalyzed_audio_and_keeps_timing_before_attachment() {
        let (queue, mut pending) = rtrb::RingBuffer::new(1);
        let mut receive = Receive::new(8000, PhoneDigits::InBand, queue, Arc::default()).unwrap();
        assert_eq!(receive.input(Input::Digit('7'), None, 11, 1, 9), Ok(1));
        assert!(pending.pop().is_err());

        let silence = [0.0; 128];
        let audio = |start, pcm| Input::Audio {
            start,
            pcm,
            born_ns: None,
            concealed: false,
        };
        assert_eq!(receive.input(audio(0, &[]), None, 12, 2, 10), Ok(0));
        assert_eq!(receive.input(audio(0, &silence), None, 12, 2, 10), Ok(0));
        assert_eq!(
            receive.input(audio(0, &silence[..64]), None, 13, 2, 10),
            Ok(64)
        );
        assert_eq!(
            receive.input(audio(64, &silence[64..]), None, 14, 2, 10),
            Ok(64)
        );

        assert_eq!(
            receive.input(
                Input::Gap {
                    start: 128,
                    count: 64
                },
                None,
                23,
                3,
                20
            ),
            Ok(64)
        );
        assert_eq!(
            receive.input(
                Input::Adaptation {
                    start: 192,
                    count: 64
                },
                None,
                24,
                3,
                20
            ),
            Ok(1)
        );
        assert_eq!(receive.input(Input::Discontinuity, None, 31, 4, 30), Ok(1));
        assert_eq!(receive.revision(), Some(0));
        assert!(pending.pop().is_err());
    }
}

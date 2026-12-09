//! Source-rate detection and retained mute metadata; the provider owns raw retries.
use super::MAX_PEER_INPUT_SAMPLES;
use crate::{
    Error,
    link::ring::{InboundProducer, MuteSpan},
};
use rpt_advanced_core::{audio::DtmfDetector, link::PeerSignals};

const EMPTY: MuteSpan = MuteSpan { start: 0, end: 0 };

/// Collect valid lookback in this burst's half-open window before opening mute.
fn collect_mute_start(
    first: &mut Option<u64>,
    signals: Option<&PeerSignals>,
    start: u64,
    end: u64,
    burst_start: u64,
    range: std::ops::Range<i64>,
) {
    let from = start.saturating_add_signed(range.start).max(burst_start);
    let to = start.saturating_add_signed(range.end).min(end);
    if from < to {
        *first = Some(first.map_or(from, |old| old.min(from)));
        if let Some(signals) = signals {
            signals.set_dtmf_muted(true);
        }
    }
}

#[derive(Clone, Copy)]
struct Cached {
    epoch: u64,
    start: u64,
    count: usize,
    next: usize,
    concealed: bool,
}

pub(in crate::link) struct Decoded<'a> {
    pub start: u64,
    pub pcm: &'a [f32],
    pub epoch: u64,
    pub concealed: bool,
}

/// One serial receive owner. Cached metadata describes transformed samples in
/// PeerSession's existing scratch block; raw rejected PCM remains provider-owned.
pub(in crate::link) struct SourceIngress {
    detector: DtmfDetector,
    partition: usize,
    private: bool,
    pending_tone: bool,
    muting: bool,
    command_muted: bool,
    generation: u64,
    burst_start: Option<u64>,
    cursor: u64,
    cached: Option<Cached>,
    spans: [MuteSpan; 64],
    span_count: usize,
    pending_mute: Option<MuteSpan>,
}

// PeerIo admits at most 4096 samples, divided into partitions of at least 64 samples.
// Each pass appends at most 64 ranges; merging can only reduce that count.
fn span(spans: &mut [MuteSpan; 64], count: &mut usize, start: u64, end: u64) {
    if start >= end {
        return;
    }
    if *count != 0 && start <= spans[*count - 1].end {
        let previous = &mut spans[*count - 1];
        previous.start = previous.start.min(start);
        previous.end = previous.end.max(end);
    } else {
        spans[*count] = MuteSpan { start, end };
        *count += 1;
    }
}

impl SourceIngress {
    pub(super) fn new(muting: bool) -> Result<Self, Error> {
        Self::at_rate(muting, 8000, false)
    }

    pub(in crate::link) fn phone(rate: u32) -> Result<Self, Error> {
        Self::at_rate(true, rate, true)
    }

    fn at_rate(muting: bool, rate: u32, private: bool) -> Result<Self, Error> {
        if !matches!(rate, 8000 | 16000 | 48000) {
            return Err(Error::UnsupportedFormat);
        }
        Ok(Self {
            detector: DtmfDetector::at_rate(muting, rate).map_err(|_| Error::UnsupportedFormat)?,
            partition: rate as usize / 125,
            private,
            pending_tone: false,
            muting,
            command_muted: false,
            generation: 1,
            burst_start: None,
            cursor: 0,
            cached: None,
            spans: [EMPTY; 64],
            span_count: 0,
            pending_mute: None,
        })
    }

    pub(super) fn reset(&mut self) -> Result<(), Error> {
        self.detector
            .process_spans(false, &mut [], |_| {}, |_| {})
            .map_err(|_| Error::InvalidFrame)?;
        self.generation = self.generation.checked_add(1).ok_or(Error::InvalidFrame)?;
        self.command_muted = false;
        self.pending_tone = false;
        self.burst_start = None;
        self.cached = None;
        self.span_count = 0;
        self.pending_mute = None;
        Ok(())
    }
    pub(super) fn set_muting(&mut self, muting: bool) {
        self.muting = muting;
        self.detector.set_muting(muting);
    }

    fn flush_mute(&mut self, inbound: &mut InboundProducer) -> Result<bool, Error> {
        if let Some(pending) = self.pending_mute {
            if inbound
                .mute(self.generation, &[pending])
                .map_err(|_| Error::Write)?
                == 0
            {
                return Ok(false);
            }
            self.pending_mute = None;
        }
        Ok(true)
    }

    // Loss is not contiguous fresh tone. Complete only an already qualified
    // real digit; never let analysis windows straddle unknown or codec-PLC PCM.
    pub(in crate::link) fn discontinuity(
        &mut self,
        mut emit: impl FnMut(char),
    ) -> Result<(), Error> {
        let command_muted = &mut self.command_muted;
        let muting = self.muting;
        let private = self.private;
        self.pending_tone = false;
        self.detector
            .process_spans(
                false,
                &mut [],
                |digit| {
                    *command_muted = muting && (private || digit != '#');
                    emit(digit);
                },
                std::mem::drop,
            )
            .map_err(|_| Error::InvalidFrame)
    }

    /// Detection takes place once, including when the provider retries a suffix on a later read.
    pub(in crate::link) fn prepare(
        &mut self,
        signals: Option<&PeerSignals>,
        scratch: &mut [f32; MAX_PEER_INPUT_SAMPLES],
        block: &Decoded<'_>,
        mut emit: impl FnMut(char),
        mut onset: impl FnMut(),
    ) -> Result<(), Error> {
        if block.pcm.is_empty()
            || block.pcm.len() > scratch.len()
            || block.start.checked_add(block.pcm.len() as u64).is_none()
        {
            return Err(Error::InvalidFrame);
        }
        if self.cached.is_none() {
            let burst_start = *self.burst_start.get_or_insert(block.start);
            let concealed_muted =
                block.concealed && (self.command_muted || self.detector.suppressing());
            if block.concealed {
                self.discontinuity(&mut emit)?;
            }
            scratch[..block.pcm.len()].copy_from_slice(block.pcm);
            self.span_count = 0;
            // Eight-ms partitions bound the end-of-command mute granularity.
            // Each offered source block is detected once, never again on retry.
            for (part, pcm) in scratch[..block.pcm.len()]
                .chunks_mut(self.partition)
                .enumerate()
            {
                let start = block.start + (part * self.partition) as u64;
                let end = start + pcm.len() as u64;
                let was_muted = self.command_muted;
                let mut digit = None;
                let mut first = None;
                if !block.concealed {
                    self.detector
                        .process_spans(
                            true,
                            pcm,
                            |decoded| {
                                digit = Some(decoded);
                                emit(decoded);
                            },
                            |range| {
                                collect_mute_start(
                                    &mut first,
                                    signals,
                                    start,
                                    end,
                                    burst_start,
                                    range,
                                );
                            },
                        )
                        .map_err(|_| Error::InvalidFrame)?;
                }
                if self.private && !block.concealed {
                    let pending = if digit.is_some() {
                        self.detector.suppressing()
                    } else {
                        self.pending_tone || first.is_some()
                    };
                    if pending && (!self.pending_tone || digit.is_some()) {
                        onset();
                    }
                    self.pending_tone = pending;
                }
                let muted = self.muting
                    && (was_muted || first.is_some() || digit.is_some() || concealed_muted);
                if muted {
                    // The complete muted suffix already covers every detector
                    // interval in this partition; publish their union once.
                    span(
                        &mut self.spans,
                        &mut self.span_count,
                        first.unwrap_or(start),
                        end,
                    );
                }
                if !block.concealed {
                    self.command_muted = muted && (self.private || digit != Some('#'));
                }
            }
            self.cached = Some(Cached {
                epoch: block.epoch,
                start: block.start,
                count: block.pcm.len(),
                next: 0,
                concealed: block.concealed,
            });
        }
        let cached = self.cached.as_mut().ok_or(Error::InvalidFrame)?;
        if block.start != cached.start + cached.next as u64
            || block.pcm.len() > cached.count - cached.next
            || block.concealed != cached.concealed
        {
            return Err(Error::InvalidFrame);
        }
        Ok(())
    }
    pub(in crate::link) fn digit_capacity(&self, len: usize) -> usize {
        if self.cached.is_some() {
            0
        } else {
            len.div_ceil(self.partition)
        }
    }
    pub(in crate::link) fn limit(&self, offered: usize) -> usize {
        offered.min(self.cached.map_or(4096, |c| c.count - c.next))
    }
    pub(in crate::link) fn muted(&self) -> bool {
        self.command_muted || self.detector.suppressing()
    }
    pub(in crate::link) fn hold(&mut self) {
        self.command_muted = true;
    }
    pub(in crate::link) fn release(&mut self) -> bool {
        if self.pending_tone || self.cached.is_some() {
            return false;
        }
        self.command_muted = false;
        true
    }
    pub(in crate::link) fn earliest_mute(&self) -> Option<u64> {
        self.spans[..self.span_count].first().map(|span| span.start)
    }
    pub(in crate::link) fn accepted(&mut self, len: usize) -> Result<(), Error> {
        let cached = self.cached.as_mut().ok_or(Error::InvalidFrame)?;
        if len > cached.count - cached.next {
            return Err(Error::InvalidFrame);
        }
        cached.next += len;
        if cached.next == cached.count {
            self.cached = None;
        }
        Ok(())
    }
    pub(in crate::link) fn abandon(&mut self, emit: impl FnMut(char)) -> Result<(), Error> {
        self.cached = None;
        self.burst_start = None;
        self.discontinuity(emit)
    }

    pub(super) fn audio(
        &mut self,
        inbound: &mut InboundProducer,
        scratch: &mut [f32; MAX_PEER_INPUT_SAMPLES],
        block: Decoded<'_>,
        mut emit: impl FnMut(char),
    ) -> Result<usize, Error> {
        if !self.flush_mute(inbound)? || block.pcm.is_empty() {
            return Ok(0);
        }
        self.prepare(Some(inbound.signals()), scratch, &block, &mut emit, || {})?;
        let cached = self.cached.as_mut().ok_or(Error::InvalidFrame)?;
        let end = block.start + block.pcm.len() as u64;
        let mut offered = [EMPTY; 64];
        let mut count = 0;
        for interval in &self.spans[..self.span_count] {
            span(
                &mut offered,
                &mut count,
                interval.start,
                interval.end.min(end),
            );
        }
        let accepted = inbound
            .write_received_tagged(
                &scratch[cached.next..cached.next + block.pcm.len()],
                self.generation,
                block.start,
                &offered[..count],
                cached.epoch,
            )
            .map_err(|_| Error::Write)?;
        cached.next += accepted;
        self.cursor = block.start + accepted as u64;
        if cached.next == cached.count {
            self.cached = None;
        }
        if accepted != 0 {
            inbound
                .signals()
                .set_dtmf_muted(self.command_muted || self.detector.suppressing());
        }
        Ok(accepted)
    }

    pub(super) fn gap(
        &mut self,
        inbound: &mut InboundProducer,
        start: u64,
        count: usize,
        emit: impl FnMut(char),
    ) -> Result<usize, Error> {
        if self.cached.is_some() {
            return Err(Error::InvalidFrame);
        }
        if !self.flush_mute(inbound)? {
            return Ok(0);
        }
        self.discontinuity(emit)?;
        inbound.signals().set_dtmf_muted(self.command_muted);
        let accepted = inbound
            .gap(count.min(4096) as u64)
            .map_err(|_| Error::Write)?;
        self.cursor = start + accepted;
        if self.command_muted && accepted != 0 {
            self.pending_mute = Some(MuteSpan {
                start,
                end: self.cursor,
            });
            self.flush_mute(inbound)?;
        }
        Ok(accepted as usize)
    }

    pub(super) fn finish(
        &mut self,
        inbound: &mut InboundProducer,
        mut emit: impl FnMut(char),
    ) -> Result<bool, Error> {
        if self.cached.is_some() {
            return Err(Error::InvalidFrame);
        }
        if !self.flush_mute(inbound)? {
            return Ok(false);
        }
        // A successful finish immediately installs PeerSession's finite token;
        // further polls use that token rather than finishing the source again.
        self.discontinuity(&mut emit)?;
        self.command_muted = false;
        inbound.signals().set_dtmf_muted(false);
        Ok(true)
    }

    pub(super) fn timeout(&mut self, inbound: &InboundProducer) {
        self.command_muted = false;
        if self.cached.is_none() && self.pending_mute.is_none() {
            inbound
                .signals()
                .set_dtmf_muted(self.detector.suppressing());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::five_tone;
    use super::*;
    use crate::link::ring::{InboundPolicy, InboundRing, tests::delayed_mute_endpoints};

    #[test]
    fn clipped_empty_spans_are_ignored_and_disjoint_metadata_is_bounded() {
        let signals = PeerSignals::new();
        let mut first = None;
        collect_mute_start(&mut first, Some(&signals), 100, 164, 100, -64..0);
        assert_eq!(first, None);
        assert!(!signals.dtmf_muted());
        collect_mute_start(&mut first, Some(&signals), 100, 164, 100, 32..100);
        assert_eq!(first, Some(132));
        assert!(signals.dtmf_muted());
        collect_mute_start(&mut first, Some(&signals), 100, 164, 100, -32..16);
        assert_eq!(first, Some(100));
        let mut spans = [EMPTY; 64];
        let mut count = 0;
        span(&mut spans, &mut count, 10, 10);
        span(&mut spans, &mut count, 10, 9);
        assert_eq!(count, 0);
        for index in 0..64 {
            span(&mut spans, &mut count, index * 2, index * 2 + 1);
        }
        assert_eq!(count, 64);
        assert_eq!((spans[63].start, spans[63].end), (126, 127));
    }

    #[test]
    fn qualified_digits_end_at_loss_and_concealment_remains_muted_without_redecoding() {
        for (concealed, muting, digit) in [
            (false, true, '5'),
            (true, true, '5'),
            (false, false, '5'),
            (true, false, '5'),
            (false, true, '#'),
            (true, true, '#'),
        ] {
            let (mut inbound, _) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
            let mut source = SourceIngress::new(muting).unwrap();
            let mut scratch = [0.0; 4096];
            let mut digits = Vec::new();
            assert_eq!(
                source.audio(
                    &mut inbound,
                    &mut scratch,
                    Decoded {
                        epoch: 0,
                        start: 0,
                        pcm: &[],
                        concealed: false
                    },
                    |_| {}
                ),
                Ok(0)
            );
            let tone = if digit == '#' {
                (0..256)
                    .map(|n| {
                        let phase = n as f32 * std::f32::consts::TAU / 8000.0;
                        0.25 * ((phase * 941.0).sin() + (phase * 1477.0).sin())
                    })
                    .collect()
            } else {
                five_tone(256)
            };
            assert_eq!(
                source.audio(
                    &mut inbound,
                    &mut scratch,
                    Decoded {
                        epoch: 0,
                        start: 0,
                        pcm: &tone,
                        concealed: false
                    },
                    |digit| digits.push(digit)
                ),
                Ok(256)
            );
            if concealed {
                assert_eq!(
                    source.audio(
                        &mut inbound,
                        &mut scratch,
                        Decoded {
                            epoch: 0,
                            start: 256,
                            pcm: &tone[..160],
                            concealed: true
                        },
                        |digit| digits.push(digit)
                    ),
                    Ok(160)
                );
            } else {
                assert_eq!(
                    source.gap(&mut inbound, 256, 160, |digit| digits.push(digit)),
                    Ok(160)
                );
            }
            assert_eq!(digits, [digit]);
            assert_eq!(inbound.signals().dtmf_muted(), muting && digit != '#');
            source.timeout(&inbound);
            assert!(!inbound.signals().dtmf_muted());
            assert_eq!(
                source.finish(&mut inbound, |digit| digits.push(digit)),
                Ok(true)
            );
            assert_eq!(digits, [digit]);
        }
    }

    #[test]
    fn receive_source_rejects_invalid_blocks_without_spending_sample_credit() {
        assert!(matches!(
            SourceIngress::phone(44_100),
            Err(Error::UnsupportedFormat)
        ));
        let mut source = SourceIngress::phone(48_000).unwrap();
        let mut scratch = [0.0; MAX_PEER_INPUT_SAMPLES];
        let too_large = [0.0; MAX_PEER_INPUT_SAMPLES + 1];
        let quiet = [0.0; 120];
        let mut offer = |source: &mut SourceIngress, start, pcm| {
            source.prepare(
                None,
                &mut scratch,
                &Decoded {
                    epoch: 0,
                    start,
                    pcm,
                    concealed: false,
                },
                |_| panic!("silence cannot contain a digit"),
                || panic!("silence cannot start a digit"),
            )
        };
        for (start, pcm) in [(0, &[][..]), (0, too_large.as_slice()), (u64::MAX, &quiet)] {
            assert_eq!(offer(&mut source, start, pcm), Err(Error::InvalidFrame));
            assert!(source.release());
        }

        offer(&mut source, 300, &quiet).unwrap();
        source.accepted(80).unwrap();
        assert_eq!(source.accepted(41), Err(Error::InvalidFrame));
        assert_eq!(source.limit(120), 40);
        offer(&mut source, 380, &quiet[80..]).unwrap();
        source.accepted(40).unwrap();
        assert!(source.release());
        assert_eq!(source.limit(120), 120);
    }

    #[test]
    fn private_command_mute_waits_for_buffered_audio_and_a_pending_digit() {
        let mut source = SourceIngress::phone(8000).unwrap();
        let mut scratch = [0.0; MAX_PEER_INPUT_SAMPLES];
        let quiet = [0.0; 160];
        let tone = five_tone(256);
        let mut digits = Vec::new();
        let mut onsets = 0;

        source.hold();
        let mut offer = |source: &mut SourceIngress, start, pcm| {
            source.prepare(
                None,
                &mut scratch,
                &Decoded {
                    epoch: 0,
                    start,
                    pcm,
                    concealed: false,
                },
                |digit| digits.push(digit),
                || onsets += 1,
            )
        };
        offer(&mut source, 0, &quiet).unwrap();
        assert_eq!(source.digit_capacity(quiet.len()), 0);
        source.accepted(80).unwrap();
        assert!(!source.release());
        assert!(source.muted());

        // The retained suffix keeps its first analysis and releases the
        // command only after the source has acknowledged all its samples.
        offer(&mut source, 80, &quiet[80..]).unwrap();
        source.accepted(80).unwrap();
        assert!(source.release());
        assert!(!source.muted());

        offer(&mut source, 160, &tone).unwrap();
        source.accepted(tone.len()).unwrap();
        assert!(onsets > 0);
        assert!(!source.release());
        source.discontinuity(|digit| digits.push(digit)).unwrap();
        assert_eq!(digits, ['5']);
        assert!(source.release());
        assert!(!source.muted());
    }

    #[test]
    fn enabling_muting_during_digit_completion_preserves_the_completed_command() {
        let (mut inbound, _) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
        let mut source = SourceIngress::new(false).unwrap();
        let mut scratch = [0.0; 4096];
        let mut digits = Vec::new();
        // Two 12.75-ms analysis windows qualify the tone; two quiet windows
        // leave its completion pending until the third quiet window below.
        for (start, pcm) in [(0, five_tone(204)), (204, vec![0.0; 204])] {
            assert_eq!(
                source.audio(
                    &mut inbound,
                    &mut scratch,
                    Decoded {
                        epoch: 0,
                        start,
                        pcm: &pcm,
                        concealed: false
                    },
                    |digit| digits.push(digit)
                ),
                Ok(pcm.len())
            );
        }
        assert!(digits.is_empty());
        source.set_muting(true);
        assert_eq!(
            source.audio(
                &mut inbound,
                &mut scratch,
                Decoded {
                    epoch: 0,
                    start: 408,
                    pcm: &[0.0; 102],
                    concealed: false
                },
                |digit| digits.push(digit)
            ),
            Ok(102)
        );
        assert_eq!(digits, ['5']);
        assert!(inbound.signals().dtmf_muted());
    }

    #[test]
    fn full_ring_gap_keeps_command_muting_without_fabricating_sample_credit() {
        let (mut inbound, _) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
        let mut source = SourceIngress::new(true).unwrap();
        let mut scratch = [0.0; 4096];
        let mut digits = Vec::new();
        for (start, pcm) in [
            (0, five_tone(256)),
            (256, vec![0.0; 4096]),
            (4352, vec![0.0; 1824]),
        ] {
            assert_eq!(
                source.audio(
                    &mut inbound,
                    &mut scratch,
                    Decoded {
                        epoch: 0,
                        start,
                        pcm: &pcm,
                        concealed: false
                    },
                    |digit| digits.push(digit)
                ),
                Ok(pcm.len())
            );
        }
        assert_eq!(digits, ['5']);
        assert_eq!(source.gap(&mut inbound, 6176, 1, |_| {}), Ok(0));
        assert!(inbound.signals().dtmf_muted());
        assert_eq!(
            inbound.observer().observe().unwrap().available_samples,
            6176
        );
    }

    #[test]
    fn rejected_pcm_suffix_must_keep_position_length_and_concealment_identity() {
        let (mut inbound, _) = InboundRing::open(8000, InboundPolicy::Echo).unwrap();
        assert_eq!(inbound.write(&[0.1; 4096]), Ok(4096));
        let mut source = SourceIngress::new(true).unwrap();
        let mut scratch = [0.0; 4096];
        let pcm = five_tone(4096);
        assert_eq!(
            source.audio(
                &mut inbound,
                &mut scratch,
                Decoded {
                    epoch: 0,
                    start: 4096,
                    pcm: &pcm,
                    concealed: false
                },
                |_| {}
            ),
            Ok(2080)
        );
        let remaining = &pcm[2080..];
        for (start, samples, concealed) in [
            (6177, remaining, false),
            (6176, &pcm[..2017], false),
            (6176, remaining, true),
        ] {
            assert_eq!(
                source.audio(
                    &mut inbound,
                    &mut scratch,
                    Decoded {
                        epoch: 0,
                        start,
                        pcm: samples,
                        concealed
                    },
                    |_| {}
                ),
                Err(Error::InvalidFrame)
            );
        }
        assert_eq!(
            source.gap(&mut inbound, 6176, 1, |_| {}),
            Err(Error::InvalidFrame)
        );
        assert_eq!(
            source.finish(&mut inbound, |_| {}),
            Err(Error::InvalidFrame)
        );
        assert_eq!(
            source.audio(
                &mut inbound,
                &mut scratch,
                Decoded {
                    epoch: 0,
                    start: 6176,
                    pcm: remaining,
                    concealed: false
                },
                |_| {}
            ),
            Ok(0)
        );
        assert_eq!(
            inbound.observer().observe().unwrap().available_samples,
            6176
        );
        source.timeout(&inbound);
        assert!(inbound.signals().dtmf_muted());
    }

    #[test]
    fn pending_mute_metadata_stalls_audio_gap_and_finish_without_replaying_digits() {
        for operation in 0..3 {
            let (mut inbound, _) = delayed_mute_endpoints(false);
            let mut source = SourceIngress::new(true).unwrap();
            let mut scratch = [0.0; 4096];
            let mut digits = Vec::new();
            assert_eq!(
                source.audio(
                    &mut inbound,
                    &mut scratch,
                    Decoded {
                        epoch: 0,
                        start: 0,
                        pcm: &five_tone(256),
                        concealed: false
                    },
                    |digit| digits.push(digit)
                ),
                Ok(256)
            );
            assert_eq!(
                source.gap(&mut inbound, 256, 160, |digit| digits.push(digit)),
                Ok(160)
            );
            source.timeout(&inbound);
            assert!(inbound.signals().dtmf_muted());
            match operation {
                0 => assert_eq!(
                    source.audio(
                        &mut inbound,
                        &mut scratch,
                        Decoded {
                            epoch: 0,
                            start: 416,
                            pcm: &[],
                            concealed: false
                        },
                        |digit| digits.push(digit)
                    ),
                    Ok(0)
                ),
                1 => assert_eq!(
                    source.gap(&mut inbound, 416, 1, |digit| digits.push(digit)),
                    Ok(0)
                ),
                _ => assert_eq!(
                    source.finish(&mut inbound, |digit| digits.push(digit)),
                    Ok(false)
                ),
            }
            assert_eq!(inbound.observer().observe().unwrap().available_samples, 416);
            assert_eq!(
                source.finish(&mut inbound, |digit| digits.push(digit)),
                Ok(true)
            );
            assert_eq!(digits, ['5']);
            assert!(!inbound.signals().dtmf_muted());
        }
        let (mut inbound, _) = delayed_mute_endpoints(true);
        let mut source = SourceIngress::new(true).unwrap();
        let mut scratch = [0.0; 4096];
        assert_eq!(
            source.audio(
                &mut inbound,
                &mut scratch,
                Decoded {
                    epoch: 0,
                    start: 0,
                    pcm: &five_tone(256),
                    concealed: false
                },
                |_| {}
            ),
            Ok(256)
        );
        assert_eq!(
            source.gap(&mut inbound, 256, 160, |_| {}),
            Err(Error::Write)
        );
        assert_eq!(source.finish(&mut inbound, |_| {}), Err(Error::Write));
    }
}

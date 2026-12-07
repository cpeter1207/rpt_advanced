//! Admit Opus only after the exact station grant and the receiver's timed sample lease.

use super::*;
use crate::{
    host::webrtc::Endpoint,
    status_meter::{Reader, Span, Tap},
};
use rptadv_jitter_client::{Admission, Jitter, JitterProvider, Kind};
use webrtc::{
    Frequency, ReceiveGate, RtpPacket, SenderFeedback, Ssrc,
    channel::{Control, Coordinate, Lease, Reference},
    opus::{CLOCK_HZ, DecodeSpan, OpusDecoder, RECEIVE_FRAMES},
    quality::ReceiverQuality,
    reports::SenderReports,
};

pub(super) const MAX_RTP_PAYLOAD: usize = 65_527;
const KEY_LIFETIME: Duration = Duration::from_millis(TIMING_LIFETIME_MS as u64);
const INITIAL_KEY_WAIT: Duration = Duration::from_millis(500);
const MAX_MEDIA_AGE: Duration = Duration::from_millis(200);
const MAX_RTP_GAP: u64 = CLOCK_HZ as u64 / 5;
const RTP_OBSERVATION_INTERVAL: Duration = Duration::from_millis(250);
const FRAME_ORIGINS: usize = 48;

pub(super) struct Receiver {
    clock: Instant,
    binding: String,
    generation: u64,
    next_grant: u64,
    observation: Arc<Mutex<WebRtcObservation>>,
    keys: Arc<ReceiveStatus>,
    decoded: Tap,
    decoded_reader: Reader,
    reports: SenderReports,
    source: Option<(Ssrc, u64)>,
    talk: Option<Talk>,
    last_timestamp_end: Option<u64>,
    writer_frame: Option<u64>,
    decoder: OpusDecoder,
    jitter: Jitter,
    received: HashMap<u64, Instant>,
    packet: Vec<u8>,
    pcm: Vec<f32>,
    spans: [DecodeSpan; FRAME_ORIGINS],
    waiting: Option<Pending>,
}

struct Talk {
    id: u64,
    start_deadline: Instant,
    observed: bool,
    watermark: Option<u64>,
    gate: ReceiveGate,
    reference: Option<Reference>,
    next_rtp: Option<u64>,
    last_observation: Option<ReportedRtp>,
}

struct ReportedRtp {
    end: u64,
    received_at: Instant,
    reported_at: Instant,
}

struct Pending {
    rtp_start: u64,
    skip: usize,
    end: usize,
    gap: u64,
    spans: usize,
    birth: Instant,
}

impl Receiver {
    pub(super) fn new(
        provider: &OpusProvider,
        jitter: &Arc<JitterProvider>,
        key: WorkKey,
        binding: Id,
        observation: Arc<Mutex<WebRtcObservation>>,
        keys: Arc<ReceiveStatus>,
    ) -> Result<Self, ()> {
        let decoder = provider.decoder(MAX_RTP_PAYLOAD).map_err(|_| ())?;
        if !decoder.supports_provenance() {
            return Err(());
        }
        let (decoded, decoded_reader) = Tap::new();
        Ok(Self {
            clock: Instant::now(),
            binding: binding.to_string(),
            generation: key.ice_generation,
            next_grant: 0,
            observation,
            keys,
            decoded,
            decoded_reader,
            reports: SenderReports::default(),
            source: None,
            talk: None,
            last_timestamp_end: None,
            writer_frame: None,
            decoder,
            jitter: jitter
                .create(CLOCK_HZ, CLOCK_HZ / 400, MAX_RTP_PAYLOAD, [20, 40, 100])
                .map_err(|_| ())?,
            received: HashMap::new(),
            packet: vec![0; MAX_RTP_PAYLOAD],
            pcm: vec![0.0; RECEIVE_FRAMES],
            spans: [DecodeSpan::default(); FRAME_ORIGINS],
            waiting: None,
        })
    }

    /// The old graph retires its accepted prefix. A compatible redirect keeps
    /// the exact connection's clock, codec history and unaccepted suffix.
    pub(super) fn endpoint_changed(&mut self) {
        self.writer_frame = None;
    }

    /// Keep the grant and RTP high-water marks while retiring the old ICE media.
    pub(super) fn restart(&mut self, key: WorkKey, keys: Arc<ReceiveStatus>) -> Result<(), ()> {
        self.generation = key.ice_generation;
        self.keys = keys;
        self.writer_frame = None;
        self.reset()
    }

    fn reset(&mut self) -> Result<(), ()> {
        self.talk = None;
        self.waiting = None;
        self.received.clear();
        self.reports = SenderReports::default();
        self.source = None;
        {
            let mut view = self
                .observation
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            view.sender_rate = None;
            view.decoded = None;
            view.receiver_quality.clear();
        }
        self.jitter.reset().map_err(|_| ())?;
        self.decoder.reset().map_err(|_| ())
    }

    fn release(&mut self, endpoint: &Endpoint) -> Result<(), ()> {
        endpoint.ingress.signals().revoke_webrtc_receive();
        self.keys
            .observe(endpoint.clock.now_ns() / 1_000_000, false);
        self.reset()
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.talk
            .as_ref()
            .map(|talk| talk.gate.deadline().unwrap_or(talk.start_deadline))
    }

    pub(super) fn expire(&mut self, now: Instant, endpoint: &Endpoint) -> Result<(), ()> {
        if self.deadline().is_some_and(|deadline| now >= deadline)
            || self.talk.is_some()
                && (!endpoint.admitted() || endpoint.ingress.signals().rx_muted())
        {
            self.release(endpoint)?;
        }
        Ok(())
    }

    pub(super) fn control(
        &mut self,
        bytes: &[u8],
        endpoint: &Endpoint,
        driver: &mut UdpDriver,
        now: Instant,
    ) -> Result<(), ()> {
        self.expire(now, endpoint)?;
        match Control::decode(bytes) {
            Some(
                ref request @ (Control::RequestTalk { ice_generation }
                | Control::RequestObservedTalk { ice_generation }),
            ) if ice_generation.0 == self.generation
                && self.talk.is_none()
                && endpoint.admitted()
                && !endpoint.ingress.signals().rx_muted() =>
            {
                let grant = self.next_grant.checked_add(1).ok_or(())?;
                let bytes = Control::TalkGranted {
                    grant: Coordinate(grant),
                    epoch: Coordinate(grant),
                }
                .encode()
                .ok_or(())?;
                if driver
                    .write_channel(ChannelKind::Control, false, &bytes, 4096, 4096)
                    .map_err(|_| ())?
                {
                    self.next_grant = grant;
                    self.talk = Some(Talk {
                        id: grant,
                        start_deadline: now + INITIAL_KEY_WAIT,
                        observed: matches!(request, Control::RequestObservedTalk { .. }),
                        watermark: None,
                        gate: ReceiveGate::new(grant, grant, KEY_LIFETIME),
                        reference: None,
                        next_rtp: None,
                        last_observation: None,
                    });
                }
            }
            Some(Control::ReleaseTalk { grant, epoch })
                if grant == epoch && self.talk.as_ref().is_some_and(|talk| talk.id == grant.0) =>
            {
                self.release(endpoint)?;
            }
            Some(Control::Anchor { reference }) => {
                if let Some(talk) = &mut self.talk
                    && !talk.observed
                    && reference.epoch.0 == talk.id
                    && reference.binding == self.binding
                    && reference.uncertainty_ns.is_some()
                {
                    if talk
                        .reference
                        .as_ref()
                        .is_some_and(|current| current != &reference)
                    {
                        self.release(endpoint)?;
                    } else {
                        talk.reference = Some(reference);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn sender_feedback(&mut self, feedback: &SenderFeedback) {
        if let Some((ssrc, rtp)) = self.source
            && feedback.sender_info.ssrc == ssrc
        {
            let rate = self.reports.record(feedback, ssrc, rtp);
            self.observation
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .sender_rate = rate;
        }
    }

    pub(super) fn timing(
        &mut self,
        bytes: &[u8],
        endpoint: &Endpoint,
        now: Instant,
    ) -> Result<(), ()> {
        self.expire(now, endpoint)?;
        let Some(message) = Lease::decode(bytes) else {
            if let Some(record) = ReceiverQuality::decode(bytes) {
                self.receiver_quality(record, now);
            }
            return Ok(());
        };
        if let Some(talk) = &mut self.talk
            && talk.reference.is_some()
            && message.end.0.saturating_sub(message.start.0) <= u64::from(CLOCK_HZ)
            && let Some(lease) = message.with_local_expiry(now + KEY_LIFETIME)
        {
            let deadline = endpoint.clock.at_ns(lease.expires_at);
            if talk.gate.update(now, lease) {
                endpoint.ingress.signals().set_webrtc_deadline(deadline);
            }
        }
        Ok(())
    }

    fn receiver_quality(&mut self, record: ReceiverQuality, now: Instant) {
        let Some(talk) = &mut self.talk else { return };
        let Some(reference) = &talk.reference else {
            return;
        };
        if self.source.is_none()
            || record.rate_hz != CLOCK_HZ
            || !record.matches_source(
                &self.binding,
                Coordinate(talk.id),
                reference.source_generation,
                Coordinate(talk.id),
            )
            || !talk.gate.permits(now, Some(record.start.0..record.end.0))
        {
            return;
        }
        let mut view = self
            .observation
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let quantity = record.measurement.quantity();
        if let Some(previous) = view
            .receiver_quality
            .iter_mut()
            .find(|previous| previous.measurement.quantity() == quantity)
        {
            if record.end.0 > previous.end.0 {
                *previous = record;
            }
        } else {
            view.receiver_quality.push(record);
        }
    }

    pub(super) fn packet(
        &mut self,
        packet: &RtpPacket,
        driver: &mut UdpDriver,
        payload: Pt,
        endpoint: &Endpoint,
        now: Instant,
    ) -> Result<(), ()> {
        self.expire(now, endpoint)?;
        if self.waiting.is_some()
            || packet.header.payload_type != payload
            || packet.time.frequency() != Frequency::FORTY_EIGHT_KHZ
            || !endpoint.admitted()
        {
            return Ok(());
        }
        let Some(talk) = &mut self.talk else {
            return Ok(());
        };
        let Ok(shape) = self.decoder.inspect(&packet.payload) else {
            return Ok(());
        };
        let start = packet.time.numer();
        let Some(end) = start.checked_add(u64::from(shape.frames)) else {
            return self.release(endpoint);
        };
        if start as u32 != packet.header.timestamp {
            return self.release(endpoint);
        }
        if self
            .last_timestamp_end
            .is_some_and(|previous| end <= previous)
            || now.saturating_duration_since(packet.timestamp) >= MAX_MEDIA_AGE
        {
            return Ok(());
        }
        if talk
            .reference
            .as_ref()
            .is_some_and(|reference| reference.ssrc != *packet.header.ssrc)
        {
            return self.release(endpoint);
        }
        if talk.watermark.is_some_and(|cut| start < cut) {
            return Ok(());
        }
        let first_observation = talk.reference.is_none();
        // Keep refreshes on the current audio stream even if the browser's
        // predicted lease window no longer covers the arriving packet.
        if talk.observed
            && (first_observation
                || talk.last_observation.as_ref().is_some_and(|previous| {
                    start >= previous.end
                        && packet.timestamp > previous.received_at
                        && now.duration_since(previous.reported_at) >= RTP_OBSERVATION_INTERVAL
                        && talk
                            .next_rtp
                            .is_some_and(|next| start >= next && start - next < MAX_RTP_GAP)
                }))
        {
            let reference = Reference {
                binding: self.binding.clone(),
                ssrc: *packet.header.ssrc,
                epoch: Coordinate(talk.id),
                source_generation: Coordinate(self.generation),
                source_sample: Coordinate(start),
                rtp_timestamp: Coordinate(start),
                time_basis: None,
                time_ns: None,
                uncertainty_ns: None,
            };
            let observation = Control::ObservedRtp {
                reference: reference.clone(),
                received_at_ns: Coordinate(endpoint.clock.at_ns(packet.timestamp)),
            }
            .encode()
            .ok_or(())?;
            if driver
                .write_channel(ChannelKind::Control, false, &observation, 4096, 4096)
                .map_err(|_| ())?
            {
                talk.last_observation = Some(ReportedRtp {
                    end,
                    received_at: packet.timestamp,
                    reported_at: now,
                });
                if first_observation {
                    talk.reference = Some(reference);
                    talk.watermark = Some(end);
                }
            }
            if first_observation {
                return Ok(());
            }
        }
        let Some(reference) = &talk.reference else {
            return Ok(());
        };
        let uncertainty = if talk.observed {
            // Relative RTP coordinates map to themselves. In this mode the
            // sender capture clock and one-way network delay are unavailable.
            Some(0)
        } else {
            reference.uncertainty_ns.map(|span| {
                (u128::from(span.0) * u128::from(CLOCK_HZ)).div_ceil(1_000_000_000) as u64
            })
        };
        let possible = uncertainty.and_then(|frames| {
            reference
                .positions()
                .possible_source_window(talk.id, start..end, frames)
        });
        if !talk.gate.permits(now, possible) {
            return Ok(());
        }
        if self.source.is_none_or(|(_, previous)| start > previous) {
            self.source = Some((packet.header.ssrc, start));
        }
        self.received
            .retain(|_, birth| now.saturating_duration_since(*birth) < MAX_MEDIA_AGE);
        let arrival = self.ns(packet.timestamp);
        if self
            .jitter
            .put(start, shape.frames, arrival, &packet.payload)
            .map_err(|_| ())?
            == Admission::Accepted
        {
            self.received.insert(start, packet.timestamp);
        }
        Ok(())
    }

    pub(super) fn tick(&mut self, now: Instant, endpoint: &mut Endpoint) -> Result<(), ()> {
        self.expire(now, endpoint)?;
        if !self
            .talk
            .as_mut()
            .is_some_and(|talk| talk.gate.current(now))
        {
            return Ok(());
        }
        let now_ns = self.ns(now);
        for _ in 0..8 {
            if self.waiting.is_none() {
                let decision = self
                    .jitter
                    .get(now_ns, self.jitter.release_span(), &mut self.packet)
                    .map_err(|_| ())?;
                match decision.kind {
                    Kind::NotDue => break,
                    Kind::Insertion => self.jitter.advance(now_ns, 0).map_err(|_| ())?,
                    Kind::Missing => {
                        self.jitter.advance(now_ns, 0).map_err(|_| ())?;
                        // Only real captured input can start or extend the RF source.
                        // The PCM ring owns any playout concealment of this gap.
                    }
                    Kind::Packet => {
                        let Some(birth) = self.received.remove(&decision.timestamp) else {
                            self.jitter.advance(now_ns, 0).map_err(|_| ())?;
                            continue;
                        };
                        if now.saturating_duration_since(birth) >= MAX_MEDIA_AGE {
                            self.jitter.advance(now_ns, 0).map_err(|_| ())?;
                            continue;
                        }
                        let skip = usize::try_from(
                            self.last_timestamp_end
                                .map_or(0, |end| end.saturating_sub(decision.timestamp))
                                .max(u64::from(
                                    decision.start_offset.saturating_neg().max(0) as u32
                                )),
                        )
                        .map_err(|_| ())?;
                        let Ok(result) = self.decoder.decode(
                            &self.packet[..decision.length],
                            &mut self.pcm,
                            &mut self.spans,
                        ) else {
                            return self.release(endpoint);
                        };
                        if result.frames != decision.span as usize {
                            return self.release(endpoint);
                        }
                        let spans = result.span_count.ok_or(())?;
                        let start = decision.timestamp.checked_add(skip as u64).ok_or(())?;
                        let gap = self
                            .talk
                            .as_ref()
                            .and_then(|talk| talk.next_rtp)
                            .map_or(0, |next| start.saturating_sub(next));
                        if gap >= MAX_RTP_GAP {
                            return self.release(endpoint);
                        }
                        self.waiting = Some(Pending {
                            gap,
                            rtp_start: decision.timestamp,
                            skip: skip.min(result.frames),
                            end: result.frames,
                            spans,
                            birth,
                        });
                    }
                }
            }
            if let Some(mut claim) = self.waiting.take() {
                if now.saturating_duration_since(claim.birth) >= MAX_MEDIA_AGE {
                    return self.release(endpoint);
                }
                if claim.gap != 0
                    && let Some(cursor) = self.writer_frame
                {
                    let accepted = endpoint.ingress.gap(claim.gap).map_err(|_| ())?;
                    self.writer_frame = Some(cursor.checked_add(accepted).ok_or(())?);
                    claim.gap -= accepted;
                    if claim.gap != 0 {
                        self.waiting = Some(claim);
                        return Ok(());
                    }
                }
                while claim.skip < claim.end {
                    let origin = self.spans[..claim.spans]
                        .iter()
                        .find(|span| {
                            (span.offset_frames as usize
                                ..(span.offset_frames + span.frame_count) as usize)
                                .contains(&claim.skip)
                        })
                        .ok_or(())?;
                    let end = (origin.offset_frames + origin.frame_count) as usize;
                    let frames = end - claim.skip;
                    let start = self.writer_frame.unwrap_or(0);
                    let accepted = if origin.origin == 0 {
                        let accepted = endpoint
                            .ingress
                            .write_tagged(&self.pcm[claim.skip..end], self.generation, start, &[])
                            .map_err(|_| ())?;
                        if accepted != 0 {
                            endpoint.ingress.signals().set_radio_keyed(true);
                            self.keys
                                .observe(endpoint.clock.at_ns(now) / 1_000_000, true);
                            let mut observed = self
                                .observation
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            self.decoded.observe(
                                Span {
                                    graph_generation: observed.graph_generation,
                                    source_generation: self.generation,
                                    first_sample: claim
                                        .rtp_start
                                        .checked_add(claim.skip as u64)
                                        .ok_or(())?,
                                    end_ms: endpoint.clock.at_ns(claim.birth) / 1_000_000,
                                },
                                &self.pcm[claim.skip..claim.skip + accepted],
                            );
                            if let Some(reading) = self.decoded_reader.latest() {
                                observed.decoded = Some(reading);
                            }
                        }
                        accepted
                    } else if self.writer_frame.is_some() {
                        // A recovered coding unit adds only a counted source gap.
                        endpoint.ingress.gap(frames as u64).map_err(|_| ())? as usize
                    } else {
                        // The initial source anchor belongs to the first original sample.
                        claim.skip = end;
                        continue;
                    };
                    claim.skip += accepted;
                    self.writer_frame = Some(start.checked_add(accepted as u64).ok_or(())?);
                    if accepted < frames {
                        self.waiting = Some(claim);
                        return Ok(());
                    }
                }
                let end = claim.rtp_start.checked_add(claim.end as u64).ok_or(())?;
                let end = self.last_timestamp_end.map_or(end, |last| end.max(last));
                self.last_timestamp_end = Some(end);
                if let Some(talk) = &mut self.talk {
                    talk.next_rtp = Some(end);
                }
                self.jitter.advance(now_ns, 0).map_err(|_| ())?;
            }
        }
        Ok(())
    }

    fn ns(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.clock)
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::source_clock::SourceClock;
    use rpt_advanced_core::audio::LinkAudioQueue;
    use webrtc::{
        RtpWrite, SeqNo,
        opus::PACKET_FRAMES,
        quality::{Measurement, Quantity},
    };

    fn test_receiver(provider: &OpusProvider) -> (Receiver, WorkKey) {
        let key = WorkKey {
            session: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
            port: "00000000-0000-4000-8000-000000000002".parse().unwrap(),
            ice_generation: 1,
        };
        let binding: Id = "00000000-0000-4000-8000-000000000003".parse().unwrap();
        let observation = Arc::new(Mutex::new(WebRtcObservation {
            binding,
            connection_generation: key.ice_generation,
            transceive: true,
            graph_generation: 4,
            anchor: None,
            codec_input: None,
            decoded: None,
            ingress: None,
            sender_rate: None,
            receiver_quality: Vec::new(),
        }));
        let jitter = unsafe {
            JitterProvider::load(&Path::new(env!("RPT_ADVANCED_LIBDIR")).join(JITTER_LIBRARY_NAME))
        }
        .unwrap();
        (
            Receiver::new(provider, &jitter, key, binding, observation, Arc::default()).unwrap(),
            key,
        )
    }

    #[tokio::test]
    async fn opus_concealment_waits_for_original_audio_and_then_counts_as_a_gap() {
        use super::super::playout_tests::{connected_audio_with, test_provider};
        use webrtc::{MediaTime, Rtc};

        const RTP_START: u32 = 96_000;
        let frames = u64::from(PACKET_FRAMES);
        let browser = Rtc::builder()
            .set_ice_lite(false)
            .set_fingerprint_verification(true)
            .set_rtp_mode(true)
            .clear_codecs()
            .enable_opus(true, false)
            .set_rtcp_report_interval_audio(Duration::from_millis(30))
            .build(Instant::now());
        let (mut station, mut browser, mid) = connected_audio_with(browser).await;
        let payload = station.opus_payload(mid).unwrap();
        let provider = test_provider();
        let (mut receiver, key) = test_receiver(&provider);
        let mut encoder = provider.encoder().unwrap();
        let mut encoded = vec![0; provider.encoder_bytes()];
        let pcm: Vec<_> = (0..PACKET_FRAMES)
            .map(|i| (i as f32 * 0.13).sin() * 0.2)
            .collect();
        let (_, egress) = LinkAudioQueue::new(PACKET_FRAMES as usize, 2)
            .unwrap()
            .into_endpoints();
        let mut endpoint = Endpoint::for_playout_test(Arc::new(SourceClock::default()), egress);

        receiver
            .control(
                &Control::RequestObservedTalk {
                    ice_generation: Coordinate(key.ice_generation),
                }
                .encode()
                .unwrap(),
                &endpoint,
                &mut station,
                Instant::now(),
            )
            .unwrap();
        let grant = Coordinate(receiver.talk.as_ref().unwrap().id);
        let mut lease = Lease {
            grant,
            epoch: grant,
            sequence: Coordinate(0),
            start: Coordinate(u64::from(RTP_START)),
            end: Coordinate(u64::from(RTP_START) + 5 * frames),
        };
        let mut renew = |receiver: &mut Receiver, endpoint: &Endpoint, now| {
            lease.sequence.0 += 1;
            receiver
                .timing(&lease.encode().unwrap(), endpoint, now)
                .unwrap();
        };
        let phases = [
            (false, None, 0), // The first packet establishes the observed RTP reference.
            (true, None, 0),
            (false, Some(frames), 1),
            (true, Some(2 * frames), 1),
            (false, Some(3 * frames), 2),
        ];
        for (index, (concealed, expected_writer, pcm_publications)) in (0_u64..).zip(phases) {
            let start = RTP_START + u32::try_from(index * frames).unwrap();
            let bytes = if concealed {
                // This valid 20 ms TOC-only Opus packet asks the decoder to conceal the unit.
                vec![0xf8]
            } else {
                let result = encoder.encode(&pcm, &mut encoded, false).unwrap();
                assert_eq!(result.packet_frames, PACKET_FRAMES);
                encoded[..result.encoded_bytes].to_vec()
            };
            if index != 0 {
                renew(&mut receiver, &endpoint, Instant::now());
            }
            let ssrc = browser
                .write_rtp(
                    mid,
                    RtpWrite::new(
                        payload,
                        SeqNo::from(103 + index),
                        start,
                        Instant::now(),
                        bytes,
                    ),
                )
                .unwrap();
            let mut packet = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    tokio::select! {
                        event = browser.next_event() => { event.unwrap(); }
                        event = station.next_event() => {
                            if let Event::RtpPacket(packet) = event.unwrap() {
                                break packet;
                            }
                        }
                    }
                }
            })
            .await
            .expect("the test coding unit reached the negotiated receiver");
            assert_eq!((packet.header.ssrc, packet.header.timestamp), (ssrc, start));
            let mut deliver =
                |receiver: &mut Receiver, packet: &RtpPacket, endpoint: &Endpoint, now| {
                    receiver
                        .packet(packet, &mut station, payload, endpoint, now)
                        .unwrap();
                };
            let now = Instant::now();
            if index == 0 {
                let agreed_payload = packet.header.payload_type;
                let other_payload = Pt::from(0);
                assert_ne!(agreed_payload, other_payload);
                packet.header.payload_type = other_payload;
                deliver(&mut receiver, &packet, &endpoint, now);
                assert!(receiver.talk.as_ref().unwrap().reference.is_none());
                packet.header.payload_type = agreed_payload;

                let agreed_time = packet.time;
                packet.time = MediaTime::new(agreed_time.numer(), Frequency::NINETY_KHZ);
                deliver(&mut receiver, &packet, &endpoint, now);
                assert!(receiver.talk.as_ref().unwrap().reference.is_none());
                packet.time = agreed_time;

                // Opus framing code 3 requires a nonzero count of frames.
                let audio = std::mem::replace(&mut packet.payload, Arc::from([0xfb, 0]));
                assert!(receiver.decoder.inspect(&packet.payload).is_err());
                deliver(&mut receiver, &packet, &endpoint, now);
                assert!(receiver.talk.as_ref().unwrap().reference.is_none());
                packet.payload = audio;

                // This media arrived but its receiver-local backlog exceeded the age bound.
                let arrival = packet.timestamp;
                packet.timestamp = now - MAX_MEDIA_AGE;
                deliver(&mut receiver, &packet, &endpoint, now);
                assert!(receiver.talk.as_ref().unwrap().reference.is_none());
                packet.timestamp = arrival;
            } else if index == 2 {
                packet.timestamp = now - Duration::from_millis(1);
            }
            deliver(&mut receiver, &packet, &endpoint, now);
            if index == 0 {
                let reference = receiver.talk.as_ref().unwrap().reference.as_ref().unwrap();
                assert_eq!(
                    (reference.ssrc, reference.rtp_timestamp.0),
                    (*ssrc, u64::from(start))
                );
                // A lease covering the priming unit still cannot play it below the watermark.
                renew(&mut receiver, &endpoint, now);
                deliver(&mut receiver, &packet, &endpoint, now);
                assert!(receiver.received.is_empty());
            } else {
                if index == 2 {
                    let arrival = packet.timestamp;
                    packet.timestamp = now;
                    deliver(&mut receiver, &packet, &endpoint, now);
                    assert_eq!(receiver.received.get(&u64::from(start)), Some(&arrival));
                }
                let end = u64::from(start) + frames;
                tokio::time::timeout(Duration::from_secs(2), async {
                    let mut playout = interval(Duration::from_millis(4));
                    while receiver.last_timestamp_end != Some(end) {
                        playout.tick().await;
                        let now = Instant::now();
                        renew(&mut receiver, &endpoint, now);
                        receiver.tick(now, &mut endpoint).unwrap();
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("receiver did not play RTP unit at {start}"));
                if index == 2 {
                    let replay = Instant::now();
                    packet.timestamp = replay;
                    deliver(&mut receiver, &packet, &endpoint, replay);
                    assert!(receiver.received.is_empty());
                }
            }
            assert_eq!(
                receiver.writer_frame, expected_writer,
                "RTP unit at {start}"
            );
            assert_eq!(endpoint.ingress.signals().pcm_epoch(), pcm_publications);
            assert_eq!(
                endpoint.ingress.signals().radio_keyed(),
                expected_writer.is_some()
            );
        }
        let sender = receiver.source.unwrap().0;
        let observation = Arc::clone(&receiver.observation);
        let (feedback, rate) = tokio::time::timeout(Duration::from_secs(2), async {
            let mut renewals = interval(Duration::from_millis(20));
            loop {
                tokio::select! {
                    _ = renewals.tick() => renew(&mut receiver, &endpoint, Instant::now()),
                    event = browser.next_event() => { event.unwrap(); }
                    event = station.next_event() => {
                        if let Event::SenderFeedback(feedback) = event.unwrap()
                            && feedback.mid == mid
                            && feedback.sender_info.ssrc == sender
                        {
                            receiver.sender_feedback(&feedback);
                            if let Some(rate) = observation.lock().unwrap().sender_rate {
                                break (feedback, rate);
                            }
                        }
                    }
                }
            }
        })
        .await
        .expect("successive native sender reports publish one rate for the active RTP source");
        assert_eq!(rate.ssrc, *sender);
        assert!(rate.rtp_ticks.0 > 0 && rate.sender_elapsed_ns.0 > 0);
        assert!(rate.receiver_elapsed_ns.0 > 0);

        let mut previous_source = feedback;
        previous_source.sender_info.ssrc = Ssrc::from(if *sender == 33 { 34 } else { 33 });
        receiver.sender_feedback(&previous_source);
        assert_eq!(observation.lock().unwrap().sender_rate, Some(rate));

        assert_eq!(receiver.keys.key(), Some(true));
        receiver
            .control(
                &Control::ReleaseTalk {
                    grant,
                    epoch: grant,
                }
                .encode()
                .unwrap(),
                &endpoint,
                &mut station,
                Instant::now(),
            )
            .unwrap();
        assert_eq!(receiver.keys.key(), Some(false));
        assert!(receiver.deadline().is_none());
        receiver.sender_feedback(&feedback);
        assert!(observation.lock().unwrap().sender_rate.is_none());
    }

    #[tokio::test]
    async fn retired_ice_control_cannot_reopen_or_release_the_current_receive_grant() {
        use super::super::playout_tests::{connected_audio, test_provider};

        let (mut station, _browser, _) = connected_audio().await;
        let (mut receiver, key) = test_receiver(&test_provider());
        let (_, egress) = LinkAudioQueue::new(PACKET_FRAMES as usize, 2)
            .unwrap()
            .into_endpoints();
        let endpoint = Endpoint::for_playout_test(Arc::new(SourceClock::default()), egress);
        let now = Instant::now();
        let request = |generation| Control::RequestObservedTalk {
            ice_generation: Coordinate(generation),
        };
        let mut send = |receiver: &mut Receiver, message: Control| {
            receiver
                .control(&message.encode().unwrap(), &endpoint, &mut station, now)
                .unwrap();
        };

        send(&mut receiver, request(key.ice_generation));
        let retired = Coordinate(receiver.talk.as_ref().unwrap().id);
        let next = WorkKey {
            ice_generation: key.ice_generation + 1,
            ..key
        };
        receiver
            .restart(next, Arc::new(ReceiveStatus::unkeyed()))
            .unwrap();
        send(&mut receiver, request(key.ice_generation));
        assert!(receiver.deadline().is_none());

        send(&mut receiver, request(next.ice_generation));
        let current = Coordinate(receiver.talk.as_ref().unwrap().id);
        assert!(current.0 > retired.0);
        send(&mut receiver, request(next.ice_generation));
        assert_eq!(receiver.talk.as_ref().unwrap().id, current.0);
        for grant in [retired, current] {
            send(
                &mut receiver,
                Control::ReleaseTalk {
                    grant,
                    epoch: retired,
                },
            );
            assert_eq!(receiver.talk.as_ref().unwrap().id, current.0);
            assert_eq!(receiver.deadline(), Some(now + INITIAL_KEY_WAIT));
        }

        endpoint.ingress.signals().end();
        send(&mut receiver, request(next.ice_generation));
        assert!(receiver.deadline().is_none());
        assert_eq!(receiver.keys.key(), Some(false));
    }

    #[tokio::test]
    async fn sender_clock_anchor_qualifies_lease_until_expiry_or_source_change() {
        use super::super::playout_tests::{connected_audio, test_provider};
        use webrtc::channel::TimeBasis;

        let (mut station, _browser, _) = connected_audio().await;
        let (mut receiver, key) = test_receiver(&test_provider());
        let (_, egress) = LinkAudioQueue::new(PACKET_FRAMES as usize, 2)
            .unwrap()
            .into_endpoints();
        let endpoint = Endpoint::for_playout_test(Arc::new(SourceClock::default()), egress);
        let now = Instant::now();
        let request = Control::RequestTalk {
            ice_generation: Coordinate(key.ice_generation),
        }
        .encode()
        .unwrap();
        receiver
            .control(&request, &endpoint, &mut station, now)
            .unwrap();
        let grant = Coordinate(receiver.talk.as_ref().unwrap().id);
        let lease = Lease {
            grant,
            epoch: grant,
            sequence: Coordinate(1),
            start: Coordinate(96_000),
            end: Coordinate(96_960),
        };
        let renew = |receiver: &mut Receiver, lease: Lease, at| {
            receiver
                .timing(&lease.encode().unwrap(), &endpoint, at)
                .unwrap();
        };
        renew(&mut receiver, lease, now);
        assert_eq!(receiver.deadline(), Some(now + INITIAL_KEY_WAIT));

        let reference = Reference {
            binding: receiver.binding.clone(),
            ssrc: 33,
            epoch: grant,
            source_generation: Coordinate(key.ice_generation),
            source_sample: lease.start,
            rtp_timestamp: lease.start,
            time_basis: Some(TimeBasis::SessionMonotonic),
            time_ns: Some(Coordinate(2_000_000_000)),
            uncertainty_ns: Some(Coordinate(50_000)),
        };
        let mut anchor = |receiver: &mut Receiver, reference: Reference, at| {
            let message = Control::Anchor { reference }.encode().unwrap();
            receiver
                .control(&message, &endpoint, &mut station, at)
                .unwrap();
        };
        for unqualified in [
            Reference {
                epoch: Coordinate(grant.0 + 1),
                ..reference.clone()
            },
            Reference {
                binding: "00000000-0000-4000-8000-000000000004".into(),
                ..reference.clone()
            },
            Reference {
                uncertainty_ns: None,
                ..reference.clone()
            },
        ] {
            anchor(&mut receiver, unqualified, now);
            assert!(receiver.talk.as_ref().unwrap().reference.is_none());
            assert_eq!(receiver.deadline(), Some(now + INITIAL_KEY_WAIT));
        }
        anchor(&mut receiver, reference.clone(), now);
        anchor(&mut receiver, reference.clone(), now);
        assert_eq!(
            receiver.talk.as_ref().unwrap().reference,
            Some(reference.clone())
        );
        for end in [
            lease.start,
            Coordinate(lease.start.0 + u64::from(CLOCK_HZ) + 1),
        ] {
            renew(&mut receiver, Lease { end, ..lease }, now);
            assert_eq!(receiver.deadline(), Some(now + INITIAL_KEY_WAIT));
        }
        renew(&mut receiver, lease, now);
        let expiry = now + KEY_LIFETIME;
        assert_eq!(receiver.deadline(), Some(expiry));
        let later = now + Duration::from_millis(20);
        renew(&mut receiver, lease, later);
        assert_eq!(receiver.deadline(), Some(expiry));

        anchor(
            &mut receiver,
            Reference {
                ssrc: 34,
                ..reference
            },
            later,
        );
        assert_eq!(receiver.deadline(), None);
        assert_eq!(receiver.keys.key(), Some(false));

        receiver
            .control(&request, &endpoint, &mut station, later)
            .unwrap();
        assert_eq!(receiver.deadline(), Some(later + INITIAL_KEY_WAIT));
        receiver
            .expire(later + INITIAL_KEY_WAIT, &endpoint)
            .unwrap();
        assert_eq!(receiver.deadline(), None);
        assert_eq!(receiver.keys.key(), Some(false));
    }

    #[test]
    fn observations_follow_the_exact_capture_lease_and_latest_window() {
        let (mut receiver, key) = test_receiver(&super::super::playout_tests::test_provider());
        let observation = Arc::clone(&receiver.observation);
        let binding = observation.lock().unwrap().binding;
        let now = Instant::now();
        let record = ReceiverQuality {
            binding: binding.to_string(),
            epoch: Coordinate(2),
            source_generation: Coordinate(1),
            clock_epoch: Coordinate(2),
            start: Coordinate(100),
            end: Coordinate(200),
            rate_hz: CLOCK_HZ,
            timestamp: None,
            measurement: Measurement::Snr {
                db: 15.0,
                uncertainty_db: None,
            },
        };
        let observed = || observation.lock().unwrap().receiver_quality.clone();
        receiver.receiver_quality(record.clone(), now);
        let mut gate = ReceiveGate::new(2, 2, KEY_LIFETIME);
        let expires = now + KEY_LIFETIME;
        assert!(
            gate.update(
                now,
                Lease {
                    grant: Coordinate(2),
                    epoch: Coordinate(2),
                    sequence: Coordinate(1),
                    start: Coordinate(100),
                    end: Coordinate(1000),
                }
                .with_local_expiry(expires)
                .unwrap()
            )
        );
        receiver.talk = Some(Talk {
            id: 2,
            start_deadline: now + INITIAL_KEY_WAIT,
            observed: true,
            watermark: None,
            gate,
            reference: None,
            next_rtp: None,
            last_observation: None,
        });
        receiver.receiver_quality(record.clone(), now);
        receiver.talk.as_mut().unwrap().reference = Some(Reference {
            binding: binding.to_string(),
            ssrc: 33,
            epoch: Coordinate(2),
            source_generation: Coordinate(1),
            source_sample: Coordinate(100),
            rtp_timestamp: Coordinate(100),
            time_basis: None,
            time_ns: None,
            uncertainty_ns: None,
        });
        receiver.receiver_quality(record.clone(), now);
        assert!(observed().is_empty());

        receiver.source = Some((Ssrc::from(33), 100));
        for invalid in [
            ReceiverQuality {
                rate_hz: 8000,
                ..record.clone()
            },
            ReceiverQuality {
                source_generation: Coordinate(2),
                ..record.clone()
            },
            ReceiverQuality {
                start: Coordinate(99),
                ..record.clone()
            },
        ] {
            receiver.receiver_quality(invalid, now);
        }
        assert!(observed().is_empty());
        receiver.receiver_quality(record.clone(), now);
        let newer = ReceiverQuality {
            end: Coordinate(300),
            ..record.clone()
        };
        receiver.receiver_quality(newer.clone(), now);
        receiver.receiver_quality(record.clone(), now);
        let second = ReceiverQuality {
            measurement: Measurement::Unavailable {
                quantity: Quantity::Rssi,
            },
            ..record.clone()
        };
        receiver.receiver_quality(second.clone(), now);
        receiver.receiver_quality(
            ReceiverQuality {
                end: Coordinate(400),
                ..record
            },
            expires,
        );
        assert_eq!(observed(), [newer, second]);
        receiver.next_grant = 2;
        receiver.last_timestamp_end = Some(1000);
        receiver.writer_frame = Some(900);
        receiver.waiting = Some(Pending {
            rtp_start: 900,
            skip: 1,
            end: 100,
            gap: 0,
            spans: 1,
            birth: now,
        });
        receiver.endpoint_changed();
        assert!(receiver.writer_frame.is_none());
        assert_eq!(receiver.waiting.as_ref().unwrap().skip, 1);

        receiver
            .restart(
                WorkKey {
                    ice_generation: 2,
                    ..key
                },
                Arc::default(),
            )
            .unwrap();
        assert_eq!(receiver.generation, 2);
        assert_eq!(receiver.next_grant, 2);
        assert_eq!(receiver.last_timestamp_end, Some(1000));
        assert!(receiver.waiting.is_none());
        assert!(receiver.source.is_none());
        assert!(receiver.deadline().is_none());
        assert!(observed().is_empty());
    }

    #[tokio::test]
    async fn receive_backpressure_retires_a_retained_frame_at_its_original_deadline() {
        use super::super::playout_tests::{connected_audio, test_provider};
        use crate::link::ring::{InboundPolicy, InboundRing};
        use rpt_advanced_core::link::PeerSignals;

        const RTP_START: u32 = 96_000;
        const CADENCE: Duration = Duration::from_millis(20);
        let frames = u64::from(PACKET_FRAMES);
        let (mut station, mut browser, mid) = connected_audio().await;
        let payload = station.opus_payload(mid).unwrap();
        let provider = test_provider();
        let (mut receiver, key) = test_receiver(&provider);
        let mut encoder = provider.encoder().unwrap();
        let mut encoded = vec![0; provider.encoder_bytes()];
        let pcm: [f32; PACKET_FRAMES as usize] =
            std::array::from_fn(|i| (i as f32 * 0.13).sin() * 0.2);
        let (_, egress) = LinkAudioQueue::new(PACKET_FRAMES as usize, 2)
            .unwrap()
            .into_endpoints();
        let mut endpoint = Endpoint::for_playout_test(Arc::new(SourceClock::default()), egress);
        let reply = PeerSignals::for_webrtc(key.session.uuid()).reply_target();
        // Use the normal revocable receive signals and only render when releasing credit.
        let (ingress, mut consumer) =
            InboundRing::redirected(CLOCK_HZ, InboundPolicy::Peer, &reply).unwrap();
        endpoint.ingress = ingress;
        let ring = endpoint.ingress.observer();
        let origin = Instant::now();
        receiver
            .control(
                &Control::RequestObservedTalk {
                    ice_generation: Coordinate(key.ice_generation),
                }
                .encode()
                .unwrap(),
                &endpoint,
                &mut station,
                origin,
            )
            .unwrap();
        let grant = Coordinate(receiver.talk.as_ref().unwrap().id);
        let mut lease = Lease {
            grant,
            epoch: grant,
            sequence: Coordinate(0),
            start: Coordinate(u64::from(RTP_START) + frames),
            end: Coordinate(u64::from(RTP_START) + 32 * frames),
        };
        let mut renew = |receiver: &mut Receiver, endpoint: &Endpoint, now| {
            lease.sequence.0 += 1;
            receiver
                .timing(&lease.encode().unwrap(), endpoint, now)
                .unwrap();
        };
        let pending = |receiver: &Receiver| {
            receiver
                .waiting
                .as_ref()
                .map(|claim| (claim.rtp_start, claim.skip, claim.end, claim.birth))
        };
        let mut drained_credit = None;
        let mut blocked = None;
        let mut later_arrival = None;
        for index in 0..32_u32 {
            let now = origin + CADENCE * index;
            if index != 0 {
                renew(&mut receiver, &endpoint, now);
            }
            // Two missing coding units arrive when only a small amount of source space remains.
            if !(18..20).contains(&index) {
                let start = RTP_START + index * PACKET_FRAMES;
                let frame = encoder.encode(&pcm, &mut encoded, false).unwrap();
                assert_eq!(frame.packet_frames, PACKET_FRAMES);
                browser
                    .write_rtp(
                        mid,
                        RtpWrite::new(
                            payload,
                            SeqNo::from(u64::from(103 + index)),
                            start,
                            Instant::now(),
                            encoded[..frame.encoded_bytes].to_vec(),
                        ),
                    )
                    .unwrap();
                let mut packet = tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        tokio::select! {
                            event = browser.next_event() => { event.unwrap(); }
                            event = station.next_event() => {
                                if let Event::RtpPacket(packet) = event.unwrap() { break packet; }
                            }
                        }
                    }
                })
                .await
                .expect("the Opus packet reached the negotiated receiver");
                assert_eq!(packet.header.timestamp, start);
                packet.timestamp = now;
                receiver
                    .packet(&packet, &mut station, payload, &endpoint, now)
                    .unwrap();
                if blocked.is_some() {
                    assert_eq!(pending(&receiver), blocked);
                    assert!(!receiver.received.contains_key(&u64::from(start)));
                    later_arrival = Some(now);
                    break;
                }
            }
            for offset in [0, 4, 8, 12, 16] {
                let at = now + Duration::from_millis(offset);
                receiver.tick(at, &mut endpoint).unwrap();
                if let Some(claim) = &receiver.waiting {
                    if claim.gap != 0 {
                        assert!(drained_credit.is_none());
                        let observation = ring.observe().unwrap();
                        let capacity = observation.capacity_samples;
                        assert_eq!(observation.available_samples, capacity);
                        assert_eq!(claim.rtp_start, u64::from(RTP_START) + 20 * frames);
                        assert_eq!(claim.gap, 2 * frames - (capacity - 17 * frames));
                        // Release room for the gap tail and only part of this decoded packet.
                        let mut output = vec![0.0; (claim.gap + frames / 2) as usize];
                        assert!(consumer.render(&mut output).unwrap() > 0);
                        let credit = capacity - ring.observe().unwrap().available_samples;
                        assert!((claim.gap + 1..claim.gap + frames).contains(&credit));
                        drained_credit = Some(credit);
                    } else {
                        let observation = ring.observe().unwrap();
                        assert_eq!(observation.available_samples, observation.capacity_samples);
                        assert_eq!(
                            receiver.writer_frame,
                            Some(observation.capacity_samples + drained_credit.unwrap())
                        );
                        assert!(claim.skip < claim.end);
                        blocked = pending(&receiver);
                        break;
                    }
                }
            }
        }
        let retained = blocked.expect("the full ring kept an unaccepted PCM suffix");
        let mut now = later_arrival.expect("a later packet arrived while the suffix was retained");
        let expiry = retained.3 + MAX_MEDIA_AGE;
        assert!(now < expiry);
        assert!(endpoint.ingress.signals().radio_keyed());
        let publications = endpoint.ingress.signals().pcm_epoch();
        let written = receiver.writer_frame;
        while now < expiry {
            now = (now + Duration::from_millis(40)).min(expiry);
            renew(&mut receiver, &endpoint, now);
            assert_eq!(receiver.deadline(), Some(now + KEY_LIFETIME));
            receiver.tick(now, &mut endpoint).unwrap();
            if now < expiry {
                assert_eq!(pending(&receiver), Some(retained));
                assert_eq!(receiver.writer_frame, written);
                assert!(endpoint.ingress.signals().radio_keyed());
            }
        }
        assert!(receiver.waiting.is_none());
        assert!(receiver.deadline().is_none());
        assert_eq!(receiver.keys.key(), Some(false));
        assert!(!endpoint.ingress.signals().radio_keyed());
        assert_eq!(endpoint.ingress.signals().pcm_epoch(), publications);
    }
}

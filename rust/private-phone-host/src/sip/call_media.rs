//! SIP's thin RTP/codec/jitter translation into the existing product source callbacks.
use super::media::{
    AudioCodec, AudioParameters, DecodeProvenance, MediaDescription, MediaError,
    RejectedJitterShape, RtpEndpoint, RtpEvent, SendStatus, TimedAudio,
};
use crate::abi;
use crate::sip::media::TelephoneEvent;
use rptadv_codec_client::{CodecCatalog, DecodeSpan};
use rptadv_jitter_client::{Admission, Decision, Jitter, Kind, Observation};
use std::{mem::size_of, net::SocketAddr, sync::Arc};

fn rejected_range(check: &'static str, left: u64, right: u64) -> MediaError {
    MediaError::JitterShape(RejectedJitterShape::Range { check, left, right })
}

fn checked_range_end(check: &'static str, start: u64, length: u64) -> Result<u64, MediaError> {
    start
        .checked_add(length)
        .ok_or_else(|| rejected_range(check, start, length))
}

fn checked_prefix_start(check: &'static str, start: u64, prefix: u32) -> Result<u64, MediaError> {
    let prefix = u64::from(prefix);
    start
        .checked_sub(prefix)
        .ok_or_else(|| rejected_range(check, start, prefix))
}

/// Receipt shared by private digits and source retirement callbacks.
fn source_event_accepted(status: i32) -> Result<bool, MediaError> {
    match status {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(MediaError::SourceContract),
    }
}

#[derive(Clone, Copy)]
enum Pending {
    Audio {
        start: u64,
        count: usize,
        born: u64,
        prefix: u32,
        pcm_start: usize,
        // Retain encoded packet until its missing prefix has finished using PCM scratch.
        decode: Option<(usize, usize)>,
    },
    Gap {
        start: u64,
        count: u32,
    },
    Digit(u8),
}

impl Pending {
    /// A packet without a retained receipt contributes its prefix and suffix as one gap.
    fn gap_without_birth(start: u64, count: u32, prefix: u32) -> Result<Self, MediaError> {
        Ok(Self::Gap {
            start: checked_prefix_start("unknown-birth-start", start, prefix)?,
            count: count.checked_add(prefix).ok_or_else(|| {
                rejected_range("unknown-birth-count", u64::from(count), u64::from(prefix))
            })?,
        })
    }
}

/// Cumulative diagnostic projection; occupancy and delay are never cause authority.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Counters {
    duplicate_drops: u64,
    late_drops: u64,
    full_drops: u64,
    missing_span: u64,
    insertion_span: u64,
    skipped_span: u64,
    limit_resets: u64,
    overload_drops: u64,
    overload_span: u64,
}
impl Counters {
    fn read(jitter: &Jitter) -> Option<Self> {
        Self::from_observation(jitter.observe().ok()?)
    }

    fn from_observation(o: Observation) -> Option<Self> {
        let values = [
            o.duplicate_drops,
            o.late_drops,
            o.full_drops,
            o.missing_span,
            o.insertion_span,
            o.skipped_span,
            o.limit_resets,
            o.overload_drops,
            o.overload_span,
        ];
        if values.contains(&u64::MAX) {
            return None;
        }
        Some(Self {
            duplicate_drops: o.duplicate_drops,
            late_drops: o.late_drops,
            full_drops: o.full_drops,
            missing_span: o.missing_span,
            insertion_span: o.insertion_span,
            skipped_span: o.skipped_span,
            limit_resets: o.limit_resets,
            overload_drops: o.overload_drops,
            overload_span: o.overload_span,
        })
    }
}
/// One completed Packet/advance proof, consumed by its exact successor only.
#[derive(Clone, Copy)]
struct AdaptationWitness {
    start: u64,
    count: u32,
    counters: Counters,
}

impl AdaptationWitness {
    fn after_advance(start: u64, mut before: Counters, after: Counters) -> Option<Self> {
        let count = u32::try_from(after.skipped_span.checked_sub(before.skipped_span)?).ok()?;
        before.skipped_span = after.skipped_span;
        if count == 0 || before != after {
            return None;
        }
        start.checked_add(u64::from(count))?;
        Some(Self {
            start,
            count,
            counters: after,
        })
    }

    /// A matching wire interval alone cannot establish the successor's source age.
    fn proves_received_prefix(&self, born: Option<u64>, prefix: u32) -> bool {
        born.is_some() && prefix == self.count
    }

    fn survives_read(
        &self,
        before: Option<Counters>,
        after: impl FnOnce() -> Option<Counters>,
    ) -> bool {
        before == Some(self.counters) && after() == before
    }

    fn identifies_cut(
        &self,
        timestamp: u64,
        start_offset: i32,
        original: impl FnOnce(u64) -> Option<PacketReceipt>,
    ) -> bool {
        // A partial cut starts at the previous wire end. A whole-packet cut
        // has no native offset and requires the matching original receipt.
        self.start == timestamp
            || (start_offset == 0
                && original(self.start).is_some_and(|r| r.frames.get() == self.count))
    }

    fn after_accepted_put(self, before: Counters, after: Counters) -> Option<Self> {
        let cleaned = Counters {
            late_drops: after.late_drops,
            ..before
        };
        (self.counters == before && after.late_drops >= before.late_drops && cleaned == after)
            .then_some(Self {
                counters: after,
                ..self
            })
    }
}

/// The old digit tail remains readable without the optional adaptation field.
const DIGIT_TAIL_SIZE: usize = std::mem::offset_of!(abi::rptadv_peer_source_sink_v1, digit)
    + size_of::<abi::rptadv_peer_source_digit_v1>();
const ADAPTATION_TAIL_SIZE: usize =
    std::mem::offset_of!(abi::rptadv_peer_source_sink_v1, source_adaptation)
        + size_of::<abi::rptadv_peer_source_adaptation_v1>();

/// Slice only the current validated origin span; offsets never relabel retained PCM.
fn retained_span(
    spans: &[DecodeSpan],
    offset: usize,
) -> Result<(usize, DecodeProvenance), MediaError> {
    spans
        .iter()
        .find_map(|span| {
            // Validated spans cover the packet contiguously from frame zero.
            let end = span.offset_frames as usize + span.frame_count as usize;
            (offset < end).then(|| {
                let origin = if span.origin == 0 {
                    DecodeProvenance::Original
                } else {
                    DecodeProvenance::Concealed
                };
                (end - offset, origin)
            })
        })
        .ok_or(MediaError::Codec)
}

/// A single offered range, expressed on both clocks. Each accepted frame moves both.
#[derive(Clone, Copy)]
struct CreditRange {
    wire: u64,
    emitted: u64,
}

/// One bounded missing unit, prepared once and retained through exact sink credit.
struct Loss {
    count: usize,
    offset: usize,
    born: u64,
    native_concealment: bool,
}

/// Let the kernel choose a local media port in the negotiated peer's address family.
fn local_media_address(peer: SocketAddr) -> SocketAddr {
    match peer {
        SocketAddr::V4(_) => ([0, 0, 0, 0], 0).into(),
        SocketAddr::V6(_) => ([0; 8], 0).into(),
    }
}

/// One pre-answer socket/offer, never an incoming receipt or a usable media handle.
pub(crate) struct Offer {
    endpoint: RtpEndpoint,
    description: Vec<u8>,
    catalog: Arc<CodecCatalog>,
}
impl Offer {
    pub(crate) async fn new(
        route: SocketAddr,
        session: u64,
        catalog: Arc<CodecCatalog>,
    ) -> Result<Self, MediaError> {
        let media = MediaDescription {
            remote: route,
            codec: super::media::AudioProfile::Mulaw,
            receive_payload: super::media::AudioProfile::Mulaw.payload(),
            send_payload: super::media::AudioProfile::Mulaw.payload(),
            telephone_events: [Some(TelephoneEvent::symmetric(101, 8000)), None],
        };
        let endpoint =
            RtpEndpoint::bind(local_media_address(route), media, session as u32, 0).await?;
        let description = MediaDescription::offer(endpoint.local_addr()?, session)?;
        Ok(Self {
            endpoint,
            description,
            catalog,
        })
    }
    pub(crate) fn description(&self) -> &[u8] {
        &self.description
    }
    pub(crate) async fn accept(
        self,
        answer: &[u8],
        first_answer: Option<&MediaDescription>,
        jitter_provider: Arc<crate::JitterProvider>,
        delays_ms: [u32; 3],
    ) -> Result<Media, MediaError> {
        let description = MediaDescription::parse_answer(answer)?;
        if first_answer.is_some_and(|first| first != &description) {
            return Err(MediaError::UnsupportedDescription);
        }
        self.accept_description(description, jitter_provider, delays_ms)
            .await
    }

    pub(crate) async fn accept_description(
        self,
        description: MediaDescription,
        jitter_provider: Arc<crate::JitterProvider>,
        delays_ms: [u32; 3],
    ) -> Result<Media, MediaError> {
        let endpoint = self.endpoint.select_answer(description.clone()).await?;
        Media::from_endpoint(
            endpoint,
            description,
            Vec::new(),
            jitter_provider,
            delays_ms,
            &self.catalog,
        )
    }
}

/// Per-call bounded playout observations, never a network-loss percentage.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MediaObservation {
    pub(crate) jitter: Observation,
    pub(crate) decode_recovery_frames: u64,
    pub(crate) native_plc_frames: u64,
    pub(crate) fallback_frames: u64,
}

/// Receipt and inspected source span for one packet actually admitted by jitter.
#[derive(Clone, Copy)]
struct PacketReceipt {
    timestamp: u64,
    born: u64,
    frames: std::num::NonZeroU32,
}

impl PacketReceipt {
    fn new(timestamp: u64, born: u64, frames: u32) -> Option<Self> {
        Some(Self {
            timestamp,
            born,
            frames: frames.try_into().ok()?,
        })
    }
}

/// One serial media owner; product Outbound still owns PCM conversion and pacing.
pub(crate) struct Media {
    endpoint: RtpEndpoint,
    codec: AudioCodec,
    profile: AudioParameters,
    jitter: Jitter,
    delays_ms: [u32; 3],
    // Field drop order keeps native code loaded during Jitter::drop.
    _jitter_provider: Arc<crate::JitterProvider>,
    decode_recovery_frames: u64,
    native_plc_frames: u64,
    fallback_frames: u64,
    clock: Option<(u32, u64)>,
    births: [Option<PacketReceipt>; 64],
    birth_slot: usize,
    pcm: Box<[f32]>,
    packet: Box<[u8]>,
    pending: Option<Pending>,
    offset: usize,
    loss: Option<Loss>,
    // Original receipt history only; synthetic samples never refresh this lease.
    last_birth: Option<u64>,
    // Native release coordinate (includes any proven omitted packet prefix).
    wire_end: Option<u64>,
    // Next host coordinate: only actual source-sink credit moves this cursor.
    emitted_end: Option<u64>,
    decision_pending: bool,
    completed_packet_end: Option<u64>,
    adaptation_witness: Option<AdaptationWitness>,
    adaptation_cut: Option<(u64, u32)>,
    adaptation_offered: bool,
    // First source failure is terminal even while this object awaits cleanup.
    source_error: Option<MediaError>,
    host_epoch: Option<u64>,
    discontinuity: bool,
    epoch: Option<u64>,
    marker: bool,
    answer: Vec<u8>,
    pub(crate) digit_capabilities: u32,
}
impl Media {
    /// Prepare only the already-selected verified profile on the existing I/O runtime.
    /// The host retains the released jitter descriptor through call destruction.
    pub(crate) async fn new(
        offer: &[u8],
        call: u64,
        jitter_provider: Arc<crate::JitterProvider>,
        delays_ms: [u32; 3],
        catalog: &CodecCatalog,
    ) -> Result<Self, MediaError> {
        let description = MediaDescription::parse(offer)?;
        let endpoint = RtpEndpoint::bind(
            local_media_address(description.remote),
            description.clone(),
            call as u32,
            0,
        )
        .await?;
        let answer = description.answer(endpoint.local_addr()?, call)?;
        Self::from_endpoint(
            endpoint,
            description,
            answer,
            jitter_provider,
            delays_ms,
            catalog,
        )
    }
    fn from_endpoint(
        endpoint: RtpEndpoint,
        description: MediaDescription,
        answer: Vec<u8>,
        jitter_provider: Arc<crate::JitterProvider>,
        delays_ms: [u32; 3],
        catalog: &CodecCatalog,
    ) -> Result<Self, MediaError> {
        let digit_capabilities = description.digit_capabilities();
        let profile = description.codec.parameters();
        let codec = AudioCodec::from_catalog(catalog, description.codec)?;
        let jitter = jitter_provider
            .create(
                profile.pcm_rate_hz,
                profile.packet_frames,
                codec.receive_bytes(),
                delays_ms,
            )
            .map_err(|_| MediaError::Jitter)?;
        let pcm = vec![0.0; codec.receive_frames() as usize].into_boxed_slice();
        let packet = vec![0; codec.receive_bytes()].into_boxed_slice();
        Ok(Self {
            endpoint,
            codec,
            profile,
            jitter,
            delays_ms,
            _jitter_provider: jitter_provider,
            decode_recovery_frames: 0,
            native_plc_frames: 0,
            fallback_frames: 0,
            clock: None,
            births: [None; 64],
            birth_slot: 0,
            pcm,
            packet,
            pending: None,
            offset: 0,
            loss: None,
            last_birth: None,
            wire_end: None,
            emitted_end: None,
            decision_pending: false,
            completed_packet_end: None,
            adaptation_witness: None,
            adaptation_cut: None,
            adaptation_offered: false,
            source_error: None,
            host_epoch: None,
            discontinuity: true,
            epoch: None,
            marker: true,
            answer,
            digit_capabilities,
        })
    }
    pub(crate) fn set_delays(&mut self, delays_ms: [u32; 3]) -> Result<(), MediaError> {
        if self.delays_ms != delays_ms {
            self.jitter
                .set_delays(delays_ms)
                .map_err(|_| MediaError::Jitter)?;
            self.delays_ms = delays_ms;
        }
        Ok(())
    }
    /// Snapshot the serial owner's measured counters without advancing playout.
    pub(crate) fn observe(&self) -> Result<MediaObservation, MediaError> {
        Ok(MediaObservation {
            jitter: self.jitter.observe().map_err(|_| MediaError::Jitter)?,
            decode_recovery_frames: self.decode_recovery_frames,
            native_plc_frames: self.native_plc_frames,
            fallback_frames: self.fallback_frames,
        })
    }
    pub(crate) fn read_progress(
        &mut self,
        progress: &crate::progress::Progress,
    ) -> Result<(), MediaError> {
        self.read_progress_at(progress, crate::frontend::monotonic_ns())
    }

    fn read_progress_at(
        &mut self,
        progress: &crate::progress::Progress,
        now: u64,
    ) -> Result<(), MediaError> {
        if now == 0 {
            return Err(MediaError::SourceContract);
        }
        let sink = progress.sink(self.pcm_rate(), now);
        let mut result = unsafe { std::mem::zeroed() };
        // Synchronous callbacks borrow progress only for this reactor turn.
        Self::provisional_read_result(unsafe { self.read_checked(0, &sink, &mut result) })
    }

    /// A temporary socket failure during early media does not terminate the INVITE.
    pub(super) fn provisional_read_result(
        result: Result<(), MediaError>,
    ) -> Result<(), MediaError> {
        match result {
            Err(MediaError::Socket(
                libc::EINTR
                | libc::EAGAIN
                | libc::ECONNREFUSED
                | libc::ENETUNREACH
                | libc::EHOSTUNREACH
                | libc::ENOBUFS,
            )) => Ok(()),
            result => result,
        }
    }

    /// Keep the negotiated socket and native instances, starting established credit after a real empty cut.
    pub(crate) fn finish_provisional(&mut self) -> Result<(), MediaError> {
        self.endpoint.discard_incoming()?;
        self.jitter.reset().map_err(|_| MediaError::Jitter)?;
        self.codec.reset_decoder()?;
        self.births.fill(None);
        self.clock = None;
        self.last_birth = None;
        self.wire_end = None;
        self.emitted_end = None;
        self.completed_packet_end = None;
        self.pending = None;
        self.loss = None;
        self.offset = 0;
        self.decision_pending = false;
        self.adaptation_witness = None;
        self.adaptation_cut = None;
        self.adaptation_offered = false;
        self.host_epoch = None;
        self.discontinuity = true;
        Ok(())
    }

    pub(crate) fn pcm_rate(&self) -> u32 {
        self.profile.pcm_rate_hz
    }
    pub(crate) fn packet_bytes(&self) -> usize {
        self.profile.packet_bytes
    }
    pub(crate) fn packet_frames(&self) -> u32 {
        self.profile.packet_frames
    }
    pub(crate) fn answer(&self) -> &[u8] {
        &self.answer
    }
    pub(crate) fn elapsed_ms(&self) -> u32 {
        self.endpoint.elapsed_ms()
    }
    pub(crate) fn prepare(
        &mut self,
        pcm: &[f32],
        bytes: &mut [u8],
        flush: u32,
        result: &mut abi::rptadv_codec_encode_result_v1,
    ) -> i32 {
        if self.epoch.is_none() {
            return -1;
        }
        self.codec.prepare(pcm, bytes, flush, result)
    }
    pub(crate) fn reset(&mut self) -> Result<(), MediaError> {
        self.epoch = None;
        self.codec.reset_encoder()?;
        self.epoch = Some(self.endpoint.retire_audio()?);
        self.marker = true;
        Ok(())
    }
    /// One completed control digit uses negotiated event egress, never caller echo.
    pub(crate) fn send_digit(&mut self, digit: u8) -> i32 {
        self.endpoint.send_digit(digit)
    }
    pub(crate) fn send(
        &mut self,
        bytes: &[u8],
        timestamp_ms: u32,
        deadline_ms: u32,
    ) -> Result<i32, MediaError> {
        self.endpoint.poll_digit()?;
        let epoch = self.epoch.ok_or(MediaError::Retired)?;
        match self.endpoint.try_send_audio(TimedAudio {
            payload: bytes,
            marker: self.marker,
            timestamp: timestamp_ms.wrapping_mul(self.profile.rtp_clock_hz / 1000),
            deadline_ms,
            epoch,
        })? {
            SendStatus::Sent => {
                self.marker = false;
                Ok(0)
            }
            SendStatus::WouldBlock => Ok(1),
            SendStatus::Expired => Ok(2),
        }
    }
    fn timestamp(&mut self, value: u32) -> Result<u64, MediaError> {
        let extended = if let Some((previous, reference)) = self.clock {
            reference
                .checked_add_signed(i64::from(value.wrapping_sub(previous) as i32))
                .ok_or(MediaError::Retired)?
        } else {
            (1u64 << 32) + u64::from(value)
        };
        if self.clock.is_none_or(|(_, previous)| extended > previous) {
            self.clock = Some((value, extended));
        }
        extended
            .checked_mul(u64::from(self.profile.pcm_rate_hz))
            .map(|ticks| ticks / u64::from(self.profile.rtp_clock_hz))
            .ok_or(MediaError::Retired)
    }
    /// The exclusive advance is the only operation allowed to establish cause.
    fn advance_source(&mut self, now: u64) -> Result<(), MediaError> {
        self.adaptation_witness = None;
        let end = self
            .completed_packet_end
            .take()
            .filter(|end| Some(*end) == self.wire_end);
        let before = Counters::read(&self.jitter);
        self.jitter
            .advance(now, 0)
            .map_err(|_| MediaError::Jitter)?;
        if let (Some(start), Some(before), Some(after)) =
            (end, before, Counters::read(&self.jitter))
        {
            self.adaptation_witness = AdaptationWitness::after_advance(start, before, after);
        }
        Ok(())
    }
    /// Accepted puts may clean already-skipped slots, but cannot create a proof.
    fn put_source(
        &mut self,
        timestamp: u64,
        span: u32,
        now: u64,
        length: usize,
    ) -> Result<Admission, MediaError> {
        let witness = self.adaptation_witness.take();
        let before = Counters::read(&self.jitter);
        let admission = self
            .jitter
            .put(timestamp, span, now, &self.packet[..length])
            .map_err(|_| MediaError::Jitter)?;
        if let (Admission::Accepted, Some(witness), Some(before), Some(after)) =
            (&admission, witness, before, Counters::read(&self.jitter))
        {
            self.adaptation_witness = witness.after_accepted_put(before, after);
        }
        Ok(admission)
    }
    fn receipt(&self, timestamp: u64) -> Option<PacketReceipt> {
        self.births
            .iter()
            .flatten()
            .find(|r| r.timestamp == timestamp)
            .copied()
    }
    /// Continuing across a proved cut also requires original source history and matching PCM.
    fn can_bridge_audio(&self, bytes: usize, frames: u32) -> bool {
        self.last_birth.is_some() && self.codec.inspect(&self.packet[..bytes]) == Ok(frames)
    }

    fn can_bridge_cut(&self, proven: Option<AdaptationWitness>, decision: &Decision) -> bool {
        proven.is_some_and(|w| {
            w.identifies_cut(decision.timestamp, decision.start_offset, |start| {
                self.receipt(start)
            })
        }) && self.can_bridge_audio(decision.length, decision.span)
    }

    /// Bound an actual packet decision before using its encoded or PCM range.
    fn packet_span(&self, decision: &Decision) -> Result<usize, MediaError> {
        let span = decision.span as usize;
        if decision.length == 0 || span > self.pcm.len() {
            return Err(MediaError::JitterShape(RejectedJitterShape::Packet {
                bytes: decision.length,
                max_bytes: self.packet.len(),
                frames: decision.span,
                max_frames: self.pcm.len(),
                offset: decision.start_offset,
                timestamp: decision.timestamp,
                wire_end: self.wire_end,
            }));
        }
        Ok(span)
    }

    fn receive_packets(&mut self, now: u64) -> Result<Option<u8>, MediaError> {
        for _ in 0..8 {
            let codec = &self.codec;
            match self
                .endpoint
                .try_receive(&mut self.packet, &|packet| codec.inspect(packet))
            {
                Ok(None) => break,
                Ok(Some((RtpEvent::None | RtpEvent::Digit { ended: false, .. }, _))) => {}
                Ok(Some((RtpEvent::Digit { digit, ended: true }, _))) => {
                    return Ok(Some(digit));
                }
                Ok(Some((
                    RtpEvent::Audio {
                        timestamp,
                        span,
                        length,
                        ..
                    },
                    receipt,
                ))) => {
                    let timestamp = self.timestamp(timestamp)?;
                    if self.put_source(timestamp, span, now, length)? == Admission::Accepted {
                        // The sink reference was captured before this elapsed
                        // observation, so subtraction is conservatively older.
                        // Missing/overflowed mapping takes the existing gap path.
                        self.births[self.birth_slot] = std::time::Instant::now()
                            .checked_duration_since(receipt)
                            .and_then(|age| u64::try_from(age.as_nanos()).ok())
                            .and_then(|age| now.checked_sub(age))
                            .and_then(|born| PacketReceipt::new(timestamp, born, span));
                        self.birth_slot = (self.birth_slot + 1) % self.births.len();
                    }
                }
                Err(MediaError::InvalidPacket) => {
                    self.adaptation_witness = None;
                    eprintln!("phone SIP: invalid RTP packet");
                }
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    fn poll(&mut self, now: u64) -> Result<(), MediaError> {
        if let Some(digit) = self.receive_packets(now)? {
            self.pending = Some(Pending::Digit(digit));
            return Ok(());
        }
        if self.clock.is_none() {
            return Ok(());
        }
        let witness = self.adaptation_witness.take();
        let before = Counters::read(&self.jitter);
        let decision = self
            .jitter
            .get(now, self.profile.packet_frames, &mut self.packet)
            .map_err(|_| MediaError::Jitter)?;
        let witness = witness.filter(|w| w.survives_read(before, || Counters::read(&self.jitter)));
        self.completed_packet_end = None;
        match decision.kind {
            Kind::NotDue => {
                self.adaptation_witness = witness;
                return Ok(());
            }
            Kind::Packet => {
                // The neutral ABI returns the packet timestamp, not the requested
                // cursor. Positive offsets are missing prefixes; negative ones
                // trim samples that have already been released (as in IAX playout).
                let span = self.packet_span(&decision)?;
                let skip = u64::from(decision.start_offset.saturating_neg().max(0) as u32).max(
                    self.wire_end
                        .map_or(0, |end| end.saturating_sub(decision.timestamp)),
                );
                if skip >= span as u64 {
                    // An already credited gap may cover a packet returned later
                    // by native adaptation. Never publish that source range twice.
                    return self.advance_source(now);
                }
                let skip = skip as usize;
                let count = span - skip;
                let start = checked_range_end("packet-start", decision.timestamp, skip as u64)?;
                // Native chronology can include an omitted interval before this suffix.
                let mut prefix = if let Some(end) = self.wire_end {
                    u32::try_from(start - end)
                        .map_err(|_| rejected_range("packet-prefix", start, end))?
                } else {
                    decision.start_offset.max(0) as u32
                };
                let born = self.receipt(decision.timestamp).map(|r| r.born);
                // A witness belongs to the last fully credited packet. A new
                // jitter decision consumes it before changing the wire cursor or
                // requesting another discontinuity.
                let proven = witness.filter(|w| w.proves_received_prefix(born, prefix));
                if born.is_none() || prefix > decision.start_offset.max(0) as u32 {
                    // Native delay reduction can omit a prefix of this packet, or
                    // one entire admitted packet immediately before this successor.
                    // Neither creates host time, loss, or a new source generation.
                    if self.can_bridge_cut(proven, &decision) {
                        self.wire_end = Some(start);
                        prefix = 0;
                    } else {
                        // Unaccounted intervals retain the existing hard-cut authority, but
                        // the callback and its counted gap live on the host axis.
                        self.adaptation_cut = proven
                            .filter(|_| skip == 0)
                            .and_then(|w| self.emitted_end.map(|start| (start, w.count)));
                        self.discontinuity = true;
                        self.last_birth = None;
                    }
                }
                if prefix == 0 && skip == 0 && born.is_some() {
                    self.completed_packet_end = start.checked_add(count as u64);
                }
                if let Some(born) = born {
                    self.pending = Some(Pending::Audio {
                        start,
                        count,
                        born,
                        prefix,
                        pcm_start: 0,
                        decode: Some((decision.length, skip)),
                    });
                } else {
                    self.pending = Some(Pending::gap_without_birth(start, count as u32, prefix)?);
                }
            }
            Kind::Missing => {
                let end =
                    checked_range_end("missing-end", decision.timestamp, u64::from(decision.span))?;
                let start = self.wire_end.unwrap_or(decision.timestamp);
                if start < decision.timestamp {
                    // The skipped prefix and this missing span are one counted
                    // gap below, not a new RTP source. Discard the old decoder
                    // receipt rather than synthesizing across the unknown prefix.
                    self.last_birth = None;
                }
                if start >= end {
                    return self.advance_source(now);
                }
                let count = u32::try_from(end - start)
                    .map_err(|_| rejected_range("missing-count", end, start))?;
                self.pending = Some(Pending::Gap { start, count });
            }
            Kind::Insertion => {
                // Only playout time advances. The existing source/ring must not
                // see fictitious missing media or have its source cursor moved.
                return self.advance_source(now);
            }
        }
        // Keep one provider decision leased until all exact source credit lands.
        // No new RTP put/get occurs while its prefix or decoded suffix is retained.
        self.decision_pending = true;
        Ok(())
    }
    /// Validate both complete ranges before offering a single frame. Only the
    /// first range takes its host origin from the wire; no cut can rebase it.
    fn credit_range(
        &self,
        start: u64,
        offset: usize,
        count: usize,
    ) -> Result<CreditRange, MediaError> {
        let wire = checked_range_end("credit-offset", start, offset as u64)?;
        let emitted = self.emitted_end.unwrap_or(wire);
        checked_range_end("credit-end", wire, count as u64)?;
        emitted
            .checked_add(count as u64)
            .ok_or(MediaError::SourceContract)?;
        Ok(CreditRange { wire, emitted })
    }

    /// Called only with exact sink credit within a previously checked range.
    fn credit_range_prefix(&mut self, range: CreditRange, accepted: usize) {
        self.wire_end = Some(range.wire + accepted as u64);
        self.emitted_end = Some(range.emitted + accepted as u64);
    }

    /// Consume one retained loss unit. No original history means a hard counted
    /// span, never native synthesis with a fabricated current-time receipt.
    fn read_loss(
        &mut self,
        sink: &abi::rptadv_peer_source_sink_v1,
        start: u64,
        remaining: usize,
    ) -> Result<usize, MediaError> {
        let Some(born) = self.last_birth else {
            let accepted =
                unsafe { sink.gap.unwrap()(sink.context, start, remaining as u32) } as usize;
            return (accepted <= remaining)
                .then_some(accepted)
                .ok_or(MediaError::SourceContract);
        };
        if self.loss.is_none() {
            let count = remaining.min(self.pcm.len());
            // The released provider decides native-unit support, including partial
            // negotiated packets. Unsupported recovery leaves a gap and preserves PLC state.
            let native_concealment = self.codec.conceal(count as u32, &mut self.pcm[..count])?;
            if native_concealment {
                self.native_plc_frames = self.native_plc_frames.saturating_add(count as u64);
            } else {
                self.fallback_frames = self.fallback_frames.saturating_add(count as u64);
            }
            self.loss = Some(Loss {
                count,
                offset: 0,
                born,
                native_concealment,
            });
        }
        let loss = self.loss.as_mut().expect("prepared missing unit");
        let count = loss.count - loss.offset;
        let accepted = if loss.native_concealment {
            let birth = abi::rptadv_source_birth_v1 {
                struct_size: size_of::<abi::rptadv_source_birth_v1>() as u32,
                abi_version: 1,
                host_clock_epoch: sink.host_clock_epoch,
                born_ns: loss.born,
            };
            unsafe {
                sink.audio_timed.unwrap()(
                    sink.context,
                    start,
                    self.pcm[loss.offset..loss.count].as_ptr(),
                    count,
                    1,
                    &birth,
                )
            }
        } else {
            unsafe { sink.gap.unwrap()(sink.context, start, count as u32) as usize }
        };
        if accepted > count {
            return Err(MediaError::SourceContract);
        }
        loss.offset += accepted;
        if loss.offset == loss.count {
            self.loss = None;
        }
        Ok(accepted)
    }
    /// Preserve one refused PCM/digit/gap while the reactor independently services SIP.
    pub(crate) unsafe fn read(
        &mut self,
        completion: u32,
        sink: *const abi::rptadv_peer_source_sink_v1,
        output: &mut abi::rptadv_peer_source_result_v1,
    ) -> Result<(), MediaError> {
        output.progress = 0;
        output.activity = 0;
        output.finish_pending = 0;
        output.state = 3;
        output.represented_node_number = 0;
        if let Some(error) = self.source_error {
            return Err(error);
        }
        output.state = 1;
        let result = unsafe { self.read_checked(completion, sink, output) };
        if let Err(error) = result {
            // An offered/refused cause is just as terminal as an unoffered
            // witness. Never redispatch it or substitute a generic reset.
            self.source_error = Some(error);
            self.adaptation_witness = None;
            self.completed_packet_end = None;
            self.adaptation_cut = None;
            self.adaptation_offered = false;
            output.progress = 0;
            output.state = 3;
        }
        result
    }

    /// Validate and consume one source turn; the outer boundary revokes on error.
    unsafe fn read_checked(
        &mut self,
        completion: u32,
        sink: *const abi::rptadv_peer_source_sink_v1,
        output: &mut abi::rptadv_peer_source_result_v1,
    ) -> Result<(), MediaError> {
        if completion != 0 {
            return Err(MediaError::SourceContract);
        }
        // Call control continues even while the inbound source retains credit.
        self.endpoint.poll_digit()?;
        if sink.is_null() {
            return Ok(());
        }
        let size = unsafe { std::ptr::addr_of!((*sink).struct_size).read() } as usize;
        if size < DIGIT_TAIL_SIZE {
            return Err(MediaError::SourceContract);
        }
        // Copy only a checked readable prefix, never borrow an enlarged object
        // over an old allocation. A partial optional pointer is never copied.
        let mut copied: abi::rptadv_peer_source_sink_v1 = unsafe { std::mem::zeroed() };
        let readable = if size >= ADAPTATION_TAIL_SIZE {
            ADAPTATION_TAIL_SIZE
        } else {
            DIGIT_TAIL_SIZE
        };
        unsafe {
            std::ptr::copy_nonoverlapping(
                sink.cast::<u8>(),
                std::ptr::from_mut(&mut copied).cast::<u8>(),
                readable,
            )
        };
        let sink = &copied;
        if sink.abi_version != 1 {
            return Err(MediaError::SourceContract);
        }
        if sink.host_clock_epoch == 0
            || sink.audio_timed.is_none()
            || sink.gap.is_none()
            || sink.digit.is_none()
            || sink.source_discontinuity.is_none()
            || self
                .host_epoch
                .is_some_and(|epoch| epoch != sink.host_clock_epoch)
        {
            return Err(MediaError::SourceContract);
        }
        self.host_epoch = Some(sink.host_clock_epoch);
        if self.pending.is_none() {
            self.offset = 0;
            self.poll(sink.reference_now_ns)?;
        }
        if self.discontinuity {
            let result = match (self.adaptation_cut, sink.source_adaptation) {
                (Some((start, count)), Some(adaptation)) => {
                    self.adaptation_offered = true;
                    unsafe { adaptation(sink.context, start, count) }
                }
                (_, None) if self.adaptation_offered => return Err(MediaError::SourceContract),
                _ => {
                    // A legacy first offer establishes generic custody permanently;
                    // adding a tail on a retry cannot upgrade its cause.
                    self.adaptation_cut = None;
                    unsafe { sink.source_discontinuity.unwrap()(sink.context) }
                }
            };
            if !source_event_accepted(result)? {
                output.progress = 2;
                return Ok(());
            }
            self.discontinuity = false;
            self.adaptation_cut = None;
            self.adaptation_offered = false;
        }
        // Retain the complete successor while offering its missing prefix.
        let mut pending = self.pending;
        if let Some(Pending::Audio { start, prefix, .. }) = &mut pending
            && *prefix != 0
        {
            let wire = checked_prefix_start("retained-prefix", *start, *prefix)?;
            // The full prefix ends at start. Host time can trail wire time after a cut.
            let range = CreditRange {
                wire,
                emitted: self.emitted_end.unwrap_or(wire),
            };
            let accepted = self.read_loss(sink, range.emitted, *prefix as usize)?;
            *prefix -= accepted as u32;
            output.progress = if *prefix == 0 { 1 } else { 2 };
            self.pending = pending;
            self.credit_range_prefix(range, accepted);
            return Ok(());
        }
        if let Some(Pending::Audio {
            count,
            decode,
            pcm_start,
            ..
        }) = self.pending.as_mut()
        {
            if let Some((length, skip)) = decode.take() {
                let frames = *count + skip;
                self.codec
                    .decode(&self.packet[..length], &mut self.pcm[..frames])?;
                *pcm_start = skip;
                let recovered = self
                    .codec
                    .decoded_spans()
                    .iter()
                    .filter(|span| span.origin == 1)
                    .map(|span| u64::from(span.frame_count))
                    .sum::<u64>();
                self.decode_recovery_frames = self.decode_recovery_frames.saturating_add(recovered);
                if self.last_birth.is_none() {
                    self.fallback_frames = self
                        .fallback_frames
                        .saturating_add(recovered.saturating_sub(skip as u64));
                }
                // PCM and provider offsets stay intact. Only source credit moves
                // the retained cursor, including negative jitter overlap.
            }
        }
        let Some(pending) = self.pending else {
            return Ok(());
        };
        let accepted = match pending {
            Pending::Digit(symbol) => source_event_accepted(unsafe {
                sink.digit.unwrap()(sink.context, u32::from(symbol))
            })?,
            Pending::Audio {
                start,
                count,
                born,
                pcm_start,
                ..
            } => {
                if born > sink.reference_now_ns {
                    return Err(MediaError::SourceContract);
                }
                let pcm_offset = pcm_start + self.offset;
                let (span_remaining, provenance) =
                    retained_span(self.codec.decoded_spans(), pcm_offset)?;
                let remaining = (count - self.offset).min(span_remaining);
                // Recovered audio inherits admitted history, never this corrupt
                // packet's receipt. No history means a hard counted gap.
                let range = self.credit_range(start, self.offset, remaining)?;
                let source_birth = if provenance == DecodeProvenance::Original {
                    Some(born)
                } else {
                    self.last_birth
                };
                let accepted = if let Some(born) = source_birth {
                    let birth = abi::rptadv_source_birth_v1 {
                        struct_size: size_of::<abi::rptadv_source_birth_v1>() as u32,
                        abi_version: 1,
                        host_clock_epoch: sink.host_clock_epoch,
                        born_ns: born,
                    };
                    unsafe {
                        sink.audio_timed.unwrap()(
                            sink.context,
                            range.emitted,
                            self.pcm[pcm_offset..pcm_offset + remaining].as_ptr(),
                            remaining,
                            u32::from(provenance == DecodeProvenance::Concealed),
                            &birth,
                        )
                    }
                } else {
                    unsafe {
                        sink.gap.unwrap()(sink.context, range.emitted, remaining as u32) as usize
                    }
                };
                if accepted > remaining {
                    return Err(MediaError::SourceContract);
                }
                if accepted != 0 && provenance == DecodeProvenance::Original {
                    self.last_birth = Some(born);
                }
                self.offset += accepted;
                self.credit_range_prefix(range, accepted);
                self.offset == count
            }
            Pending::Gap { start, count } => {
                let remaining = count as usize - self.offset;
                let range = self.credit_range(start, self.offset, remaining)?;
                let accepted = self.read_loss(sink, range.emitted, remaining)?;
                self.offset += accepted;
                self.credit_range_prefix(range, accepted);
                self.offset == count as usize
            }
        };
        output.progress = if accepted { 1 } else { 2 };
        if accepted {
            if self.decision_pending {
                self.advance_source(sink.reference_now_ns)?;
                self.decision_pending = false;
            }
            self.pending = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;
    use std::{
        net::UdpSocket,
        time::{Duration, Instant},
    };

    #[test]
    fn source_range_errors_keep_the_exact_operation_and_coordinates() {
        let start = u64::MAX - 3;
        for check in ["packet-start", "missing-end", "credit-offset", "credit-end"] {
            assert_eq!(checked_range_end(check, start, 3), Ok(u64::MAX));
            assert_eq!(
                checked_range_end(check, start, 4),
                Err(MediaError::JitterShape(RejectedJitterShape::Range {
                    check,
                    left: start,
                    right: 4,
                }))
            );
        }
    }

    #[test]
    fn a_packet_without_a_birth_keeps_its_full_bounded_gap_or_reports_its_coordinates() {
        // Exercise the signed decision shape without allocating or emitting its size.
        let frames = 160u32;
        let prefix = u32::MAX - frames;
        assert!(matches!(
            Pending::gap_without_birth(u64::from(prefix), frames, prefix),
            Ok(Pending::Gap {
                start: 0,
                count: u32::MAX
            })
        ));
        assert_eq!(
            Pending::gap_without_birth(u64::from(prefix) + 1, frames, prefix + 1).err(),
            Some(rejected_range(
                "unknown-birth-count",
                u64::from(frames),
                u64::from(prefix) + 1
            ))
        );
        assert_eq!(
            Pending::gap_without_birth(15, frames, 16).err(),
            Some(rejected_range("unknown-birth-start", 15, 16))
        );
        assert_eq!(checked_prefix_start("retained-prefix", 16, 16), Ok(0));
        assert_eq!(
            checked_prefix_start("retained-prefix", 15, 16),
            Err(rejected_range("retained-prefix", 15, 16))
        );
    }

    #[test]
    fn incoming_and_outgoing_media_bind_an_ephemeral_port_in_the_peer_address_family() {
        for (peer, expected) in [
            ("127.0.0.1:5062", "0.0.0.0:0"),
            ("[::1]:5062", "[::]:0"),
            ("[fe80::1%3]:5062", "[::]:0"),
        ] {
            assert_eq!(
                local_media_address(peer.parse().unwrap()),
                expected.parse::<SocketAddr>().unwrap()
            );
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct AudioOffer {
        start: u64,
        frames: usize,
        epoch: u64,
        born: u64,
        original: bool,
        audible: bool,
    }

    #[derive(Default)]
    struct SourceCapture {
        audio: Vec<AudioOffer>,
        adaptations: Vec<(u64, u32)>,
        resets: u32,
        gaps: u32,
        digits: u32,
        digit_result: i32,
        credit: usize,
        overcredit: bool,
    }

    impl SourceCapture {
        fn sink(&mut self) -> abi::rptadv_peer_source_sink_v1 {
            use std::ffi::c_void;

            unsafe extern "C" fn audio(
                context: *mut c_void,
                start: u64,
                pcm: *const f32,
                frames: usize,
                concealed: u32,
                birth: *const abi::rptadv_source_birth_v1,
            ) -> usize {
                // SAFETY: Media lends the capture context, PCM and receipt for this turn.
                let capture = unsafe { &mut *context.cast::<SourceCapture>() };
                let samples = unsafe { std::slice::from_raw_parts(pcm, frames) };
                let birth = unsafe { &*birth };
                capture.audio.push(AudioOffer {
                    start,
                    frames,
                    epoch: birth.host_clock_epoch,
                    born: birth.born_ns,
                    original: concealed == 0,
                    audible: samples.iter().any(|sample| sample.abs() > 0.01),
                });
                if capture.overcredit {
                    frames + 1
                } else {
                    capture.credit.min(frames)
                }
            }

            unsafe extern "C" fn discontinuity(context: *mut c_void) -> i32 {
                unsafe { &mut *context.cast::<SourceCapture>() }.resets += 1;
                0
            }

            unsafe extern "C" fn gap(context: *mut c_void, _: u64, frames: u32) -> u32 {
                unsafe { &mut *context.cast::<SourceCapture>() }.gaps += frames;
                frames
            }

            unsafe extern "C" fn digit(context: *mut c_void, _: u32) -> i32 {
                let capture = unsafe { &mut *context.cast::<SourceCapture>() };
                capture.digits += 1;
                capture.digit_result
            }

            abi::rptadv_peer_source_sink_v1 {
                struct_size: size_of::<abi::rptadv_peer_source_sink_v1>() as u32,
                abi_version: 1,
                context: std::ptr::from_mut(self).cast(),
                audio: None,
                gap: Some(gap),
                host_clock_epoch: 7,
                reference_now_ns: crate::frontend::monotonic_ns(),
                audio_timed: Some(audio),
                source_discontinuity: Some(discontinuity),
                digit: Some(digit),
                source_adaptation: None,
            }
        }
    }

    async fn pcmu_source(
        catalog: &CodecCatalog,
        jitter: Arc<crate::JitterProvider>,
    ) -> (UdpSocket, Media) {
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = peer.local_addr().unwrap().port();
        let sdp = format!(
            "v=0\r\no=caller 1 1 IN IP4 127.0.0.1\r\ns=pcmu\r\nc=IN IP4 127.0.0.1\r\n\
             t=0 0\r\nm=audio {port} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\n"
        );
        let media = Media::new(sdp.as_bytes(), 74, jitter, [20, 40, 80], catalog)
            .await
            .unwrap();
        (peer, media)
    }

    fn read_source(
        media: &mut Media,
        completion: u32,
        sink: &abi::rptadv_peer_source_sink_v1,
    ) -> (Result<(), MediaError>, u32, u32) {
        // SAFETY: The capture and the complete owned sink and result records live
        // through this synchronous call even when a case advertises an old prefix.
        let mut output = unsafe { std::mem::zeroed() };
        let result = unsafe { media.read(completion, sink, &mut output) };
        (result, output.state, output.progress)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "current_thread")]
    async fn an_established_source_retires_on_a_refused_loopback_rtp_peer() {
        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The fixture supplies the released native jitter provider.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let (peer, mut media) = pcmu_source(&catalog, jitter).await;
        media.reset().unwrap();
        let mut capture = SourceCapture::default();
        let sink = capture.sink();
        assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 0));
        assert_eq!(capture.resets, 1);

        // The last outbound PCMU silence frame addresses a peer that just closed.
        // No pending keypad transmission can consume the socket error before receive.
        drop(peer);
        let deadline = media.elapsed_ms() + 200;
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match media.send(&[0xff; 160], 20, deadline).unwrap() {
                    0 => break,
                    1 => tokio::task::yield_now().await,
                    status => panic!("PCMU send to the retired peer returned {status}"),
                }
            }
            loop {
                let result = read_source(&mut media, 0, &sink);
                if result.0.is_err() {
                    assert_eq!(result, (Err(MediaError::Socket(libc::ECONNREFUSED)), 3, 0));
                    break;
                }
                assert_eq!(result, (Ok(()), 1, 0));
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the connected loopback socket must report its peer refusal");
        assert_eq!(
            read_source(&mut media, 0, &sink),
            (Err(MediaError::Socket(libc::ECONNREFUSED)), 3, 0)
        );
        assert!(capture.audio.is_empty());
        assert_eq!((capture.gaps, capture.digits, capture.resets), (0, 0, 1));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sip_source_retires_incompatible_sink_before_any_callback() {
        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The native fixture provisions the released jitter adapter through the local SDK.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();

        type Edit = fn(&mut abi::rptadv_peer_source_sink_v1);
        let cases: [(&str, u32, Edit); 8] = [
            ("unexpected completion", 1, |_| {}),
            ("short digit prefix", 0, |sink| {
                sink.struct_size = (DIGIT_TAIL_SIZE - 1) as u32
            }),
            ("unsupported ABI", 0, |sink| sink.abi_version = 2),
            ("missing clock epoch", 0, |sink| sink.host_clock_epoch = 0),
            ("missing timed PCM", 0, |sink| sink.audio_timed = None),
            ("missing gap", 0, |sink| sink.gap = None),
            ("missing digit", 0, |sink| sink.digit = None),
            ("missing discontinuity", 0, |sink| {
                sink.source_discontinuity = None
            }),
        ];
        for (label, completion, edit) in cases {
            let (_peer, mut media) = pcmu_source(&catalog, Arc::clone(&jitter)).await;
            let mut capture = SourceCapture::default();
            let mut sink = capture.sink();
            edit(&mut sink);
            assert_eq!(
                read_source(&mut media, completion, &sink),
                (Err(MediaError::SourceContract), 3, 0),
                "{label}"
            );

            let valid = capture.sink();
            assert_eq!(
                read_source(&mut media, 0, &valid),
                (Err(MediaError::SourceContract), 3, 0),
                "{label}: terminal source accepted a new sink"
            );
            assert!(capture.audio.is_empty(), "{label}");
            assert_eq!(
                (capture.resets, capture.gaps, capture.digits),
                (0, 0, 0),
                "{label}"
            );
        }
    }

    #[test]
    fn only_an_isolated_native_skip_survives_accepted_packet_cleanup() {
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The native fixture supplies the released jitter provider.
        let provider = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let mut jitter = provider.create(8_000, 160, 240, [40, 60, 500]).unwrap();
        let pcmu = [0x99; 160];
        let mut wire = [0; 240];
        // The released adapter's steady 20 ms trace reduces its delay from 60 to 40 ms.
        let (witness, before, after) = (0..100u64)
            .find_map(|i| {
                let arrived = 20_000_000 * i;
                let due = 60_000_000 + arrived;
                assert_eq!(
                    jitter.put(1000 + 160 * i, 160, arrived, &pcmu).unwrap(),
                    Admission::Accepted
                );
                let decision = jitter.get(due, 160, &mut wire).unwrap();
                let before = Counters::read(&jitter).unwrap();
                jitter.advance(due, 0).unwrap();
                let after = Counters::read(&jitter).unwrap();
                if decision.kind != Kind::Packet {
                    return None;
                }
                let end = decision.timestamp + u64::from(decision.span);
                AdaptationWitness::after_advance(end, before, after).map(|w| (w, before, after))
            })
            .expect("a received PCMU packet must establish a native delay reduction");

        assert_eq!(
            u64::from(witness.count),
            after.skipped_span - before.skipped_span
        );
        assert!(AdaptationWitness::after_advance(witness.start, after, after).is_none());
        assert!(AdaptationWitness::after_advance(u64::MAX, before, after).is_none());

        // Apply independent changes to this observed snapshot. Only monotonic
        // cleanup of the late queue may accompany an accepted put.
        let late = Counters {
            late_drops: after.late_drops + 1,
            ..after
        };
        let unrelated = Counters {
            duplicate_drops: after.duplicate_drops + 1,
            ..after
        };
        assert!(witness.survives_read(Some(after), || Some(after)));
        assert!(!witness.survives_read(Some(after), || Some(unrelated)));
        assert!(!witness.survives_read(Some(before), || panic!("a stale witness")));

        let subsequent = witness.start + u64::from(witness.count);
        let receipt = |start| PacketReceipt::new(start, 1, witness.count);
        assert!(witness.identifies_cut(subsequent, 0, receipt));
        assert!(!witness.identifies_cut(subsequent, 1, receipt));
        let carried = witness.after_accepted_put(after, late).unwrap();
        assert_eq!(
            (carried.start, carried.count),
            (witness.start, witness.count)
        );
        assert!(carried.counters == late);
        assert!(witness.after_accepted_put(before, after).is_none());
        assert!(carried.after_accepted_put(late, after).is_none());
        assert!(witness.after_accepted_put(after, unrelated).is_none());
        assert!(AdaptationWitness::after_advance(witness.start, before, unrelated).is_none());

        let mut exhausted = jitter.observe().unwrap();
        exhausted.skipped_span = u64::MAX;
        assert!(Counters::from_observation(exhausted).is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn packet_shape_rejection_reports_native_extents_and_leaves_media_uncredited() {
        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The native fixture provisions the released jitter adapter.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let (_peer, mut media) = pcmu_source(&catalog, jitter).await;
        let arrival = 1_000_000_000;
        let packet = [0x99; 160];
        let frames = media.codec.inspect(&packet).unwrap();
        assert_eq!(
            media.jitter.put(9600, frames, arrival, &packet).unwrap(),
            Admission::Accepted
        );
        let mut wire = vec![0; media.packet.len()];
        let waiting = media.jitter.get(arrival, frames, &mut wire).unwrap();
        assert_eq!(waiting.kind, Kind::NotDue);
        let mut received = media
            .jitter
            .get(waiting.deadline_ns, frames, &mut wire)
            .unwrap();
        assert_eq!(received.kind, Kind::Packet);
        assert_eq!(media.packet_span(&received), Ok(160));

        // Check the typed return boundary without asking the provider to copy an invalid buffer.
        for (bytes, samples) in [(0, frames), (packet.len(), media.pcm.len() as u32 + 1)] {
            received.length = bytes;
            received.span = samples;
            assert_eq!(
                media.packet_span(&received),
                Err(MediaError::JitterShape(RejectedJitterShape::Packet {
                    bytes,
                    max_bytes: media.packet.len(),
                    frames: samples,
                    max_frames: media.pcm.len(),
                    offset: received.start_offset,
                    timestamp: 9600,
                    wire_end: None,
                }))
            );
            assert!(
                media.pending.is_none() && media.wire_end.is_none() && media.emitted_end.is_none()
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pending_private_digit_retries_until_the_sink_accepts_or_retires_it() {
        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The native fixture supplies the released jitter adapter.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        for result in [0, -1] {
            let (_peer, mut media) = pcmu_source(&catalog, Arc::clone(&jitter)).await;
            let mut capture = SourceCapture {
                digit_result: 1,
                ..Default::default()
            };
            let sink = capture.sink();
            media.pending = Some(Pending::Digit(b'5'));
            assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 2));
            assert!(matches!(media.pending, Some(Pending::Digit(b'5'))));

            capture.digit_result = result;
            if result == 0 {
                assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 1));
                assert!(media.pending.is_none());
            } else {
                let terminal = (Err(MediaError::SourceContract), 3, 0);
                assert_eq!(read_source(&mut media, 0, &sink), terminal);
                capture.digit_result = 0;
                assert_eq!(read_source(&mut media, 0, &sink), terminal);
            }
            assert_eq!(capture.digits, 2);
            assert!(capture.audio.is_empty());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sip_adaptation_cannot_change_its_callback_while_credit_is_pending() {
        unsafe extern "C" fn refuse_adaptation(
            context: *mut std::ffi::c_void,
            start: u64,
            frames: u32,
        ) -> i32 {
            // The synchronous callback borrows the capture backing the current sink.
            let capture = unsafe { &mut *context.cast::<SourceCapture>() };
            capture.adaptations.push((start, frames));
            1
        }

        unsafe extern "C" fn accept_adaptation(
            context: *mut std::ffi::c_void,
            start: u64,
            frames: u32,
        ) -> i32 {
            // The synchronous callback borrows the capture backing the current sink.
            let capture = unsafe { &mut *context.cast::<SourceCapture>() };
            capture.adaptations.push((start, frames));
            0
        }

        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // The pinned test image provides the released jitter adapter.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();

        // Exercise the checked output boundary after the jitter stage has already
        // identified a 20 ms source cut. The packet timing proof lives in poll.
        for keep_tail in [true, false] {
            let (_peer, mut media) = pcmu_source(&catalog, Arc::clone(&jitter)).await;
            let mut capture = SourceCapture::default();
            let mut sink = capture.sink();
            let range = (9_600, 160);
            media.discontinuity = true;
            media.adaptation_cut = Some(range);
            media.pending = Some(Pending::Digit(b'5'));

            sink.source_adaptation = Some(refuse_adaptation);
            assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 2));
            assert_eq!(capture.adaptations, [range]);
            assert_eq!((capture.resets, capture.digits), (0, 0));

            if keep_tail {
                sink.source_adaptation = Some(accept_adaptation);
                assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 1));
                assert_eq!(capture.adaptations, [range, range]);
                assert_eq!((capture.resets, capture.digits), (0, 1));
                assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 0));
                assert_eq!(capture.adaptations, [range, range]);
            } else {
                sink.struct_size = DIGIT_TAIL_SIZE as u32;
                assert_eq!(
                    read_source(&mut media, 0, &sink),
                    (Err(MediaError::SourceContract), 3, 0),
                );
                sink.struct_size = ADAPTATION_TAIL_SIZE as u32;
                sink.source_adaptation = Some(accept_adaptation);
                assert_eq!(
                    read_source(&mut media, 0, &sink),
                    (Err(MediaError::SourceContract), 3, 0),
                );
                assert_eq!(capture.adaptations, [range]);
                assert_eq!((capture.resets, capture.digits), (0, 0));
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sip_retained_pcm_retires_on_invalid_clock_or_credit() {
        #[derive(Clone, Copy, Debug)]
        enum Fault {
            ChangedEpoch,
            OldReference,
            Overcredit,
        }

        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The native fixture provisions the released jitter adapter through the local SDK.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();

        for fault in [Fault::ChangedEpoch, Fault::OldReference, Fault::Overcredit] {
            let (peer, mut media) = pcmu_source(&catalog, Arc::clone(&jitter)).await;
            let local = ("127.0.0.1", media.endpoint.local_addr().unwrap().port());
            let mut packet = [0x99u8; 172];
            packet[..2].copy_from_slice(&[0x80, 0]);
            packet[8..12].copy_from_slice(&74u32.to_be_bytes());
            for sequence in 1..=4u16 {
                packet[2..4].copy_from_slice(&sequence.to_be_bytes());
                packet[4..8].copy_from_slice(&(u32::from(sequence) * 160).to_be_bytes());
                assert_eq!(peer.send_to(&packet, local).unwrap(), packet.len());
            }

            let mut capture = SourceCapture {
                credit: 80,
                ..Default::default()
            };
            let mut sink = capture.sink();
            // The digit tail is a supported ABI prefix without source adaptation.
            sink.struct_size = DIGIT_TAIL_SIZE as u32;
            let deadline = Instant::now() + Duration::from_secs(4);
            let progress = loop {
                sink.reference_now_ns = crate::frontend::monotonic_ns();
                let (status, state, progress) = read_source(&mut media, 0, &sink);
                assert_eq!((status, state), (Ok(()), 1));
                if !capture.audio.is_empty() {
                    break progress;
                }
                assert!(Instant::now() < deadline, "native PCMU was not offered");
                tokio::time::sleep(Duration::from_millis(2)).await;
            };
            let first = capture.audio[0];
            assert_eq!((progress, first.frames, first.epoch), (2, 160, 7));
            assert!(first.original && first.audible && first.born > 0);
            assert_eq!((capture.resets, capture.gaps, capture.digits), (1, 0, 0));
            assert_eq!(media.emitted_end, Some(first.start + 80));

            sink.reference_now_ns = crate::frontend::monotonic_ns();
            match fault {
                Fault::ChangedEpoch => sink.host_clock_epoch += 1,
                Fault::OldReference => sink.reference_now_ns = first.born - 1,
                Fault::Overcredit => capture.overcredit = true,
            }
            assert_eq!(
                read_source(&mut media, 0, &sink),
                (Err(MediaError::SourceContract), 3, 0),
                "{fault:?}"
            );
            if matches!(fault, Fault::Overcredit) {
                assert_eq!(
                    capture.audio.as_slice(),
                    &[
                        first,
                        AudioOffer {
                            start: first.start + 80,
                            frames: 80,
                            ..first
                        }
                    ]
                );
            } else {
                assert_eq!(capture.audio.as_slice(), &[first]);
            }
            assert_eq!(media.emitted_end, Some(first.start + 80));

            let offers = capture.audio.len();
            capture.overcredit = false;
            let valid = capture.sink();
            assert_eq!(
                read_source(&mut media, 0, &valid),
                (Err(MediaError::SourceContract), 3, 0)
            );
            assert_eq!(capture.audio.len(), offers);
            assert_eq!((capture.resets, capture.gaps, capture.digits), (1, 0, 0));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn short_pcmu_gap_keeps_its_successor_until_prefix_credit_finishes() {
        unsafe extern "C" fn gap(context: *mut std::ffi::c_void, _: u64, frames: u32) -> u32 {
            // SAFETY: The sink lends this capture context only for this call.
            let capture = unsafe { &mut *context.cast::<SourceCapture>() };
            let accepted = capture.credit.min(frames as usize) as u32;
            capture.gaps += accepted;
            accepted
        }

        async fn due(media: &mut Media, sink: &mut abi::rptadv_peer_source_sink_v1) -> u32 {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                sink.reference_now_ns = crate::frontend::monotonic_ns();
                let (result, state, progress) = read_source(media, 0, sink);
                assert_eq!((result, state), (Ok(()), 1));
                if progress != 0 {
                    return progress;
                }
                assert!(Instant::now() < deadline, "PCMU playout did not advance");
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }

        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The native fixture uses the released jitter provider.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let (peer, mut media) = pcmu_source(&catalog, jitter).await;
        let local = media.endpoint.local_addr().unwrap();
        let mut wire = [0x99; 172];
        wire[..2].copy_from_slice(&[0x80, 0]);
        wire[8..12].copy_from_slice(&74u32.to_be_bytes());
        // Return an overlapping packet, then a short gap and its exact successor.
        // This is the same signed-offset geometry tested by the native jitter adapter.
        for (seq, timestamp, frames) in [(1u16, 1000u32, 80), (2, 1040, 160), (3, 1240, 120)] {
            assert_eq!(
                media.codec.inspect(&wire[12..12 + frames]),
                Ok(frames as u32)
            );
            wire[2..4].copy_from_slice(&seq.to_be_bytes());
            wire[4..8].copy_from_slice(&timestamp.to_be_bytes());
            assert_eq!(
                peer.send_to(&wire[..12 + frames], local).unwrap(),
                12 + frames
            );
        }

        let mut capture = SourceCapture {
            credit: usize::MAX,
            ..Default::default()
        };
        let mut sink = capture.sink();
        sink.gap = Some(gap);
        assert_eq!(due(&mut media, &mut sink).await, 1);
        assert_eq!(due(&mut media, &mut sink).await, 1);
        let [first, overlapping] = capture.audio.as_slice() else {
            panic!("expected the two original PCM offers");
        };
        let start = first.start;
        assert_eq!((start as u32, first.frames), (1000, 80));
        assert_eq!((overlapping.start, overlapping.frames), (start + 80, 120));
        assert!(first.original && overlapping.original);
        assert_eq!(capture.gaps, 0);

        capture.credit = 20;
        assert_eq!(due(&mut media, &mut sink).await, 2);
        assert!(matches!(
            media.pending,
            Some(Pending::Audio { prefix: 20, .. })
        ));
        assert_eq!(media.emitted_end, Some(start + 220));
        assert_eq!(due(&mut media, &mut sink).await, 1);
        assert!(matches!(
            media.pending,
            Some(Pending::Audio { prefix: 0, .. })
        ));
        assert_eq!(media.emitted_end, Some(start + 240));
        assert_eq!(
            capture.audio.iter().filter(|offer| offer.original).count(),
            2
        );
        let observed = media.observe().unwrap();
        assert_eq!(observed.native_plc_frames + observed.fallback_frames, 40);

        capture.credit = usize::MAX;
        assert_eq!(due(&mut media, &mut sink).await, 1);
        let successor = capture.audio.last().unwrap();
        assert!(successor.original && successor.audible);
        assert_eq!((successor.start, successor.frames), (start + 240, 120));
        assert_eq!(media.emitted_end, Some(start + 360));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_native_adaptive_cut_preserves_contiguous_audible_sip_source_credit() {
        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The native fixture supplies the released jitter provider.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let (peer, mut media) = pcmu_source(&catalog, jitter).await;
        media.set_delays([40, 60, 500]).unwrap();
        let remote = media.endpoint.local_addr().unwrap();
        let mut capture = SourceCapture {
            credit: usize::MAX,
            ..Default::default()
        };
        let mut sink = capture.sink();
        let base = sink.reference_now_ns;
        let mut packet = [0x99; 172];
        packet[..2].copy_from_slice(&[0x80, 0]);
        packet[8..12].copy_from_slice(&74u32.to_be_bytes());

        // Replay the released adapter's steady 20 ms PCMU arrival schedule.
        // Each real socket receipt is admitted at its own time; the jitter
        // decision runs on its playout clock, independently of reactor delay.
        let first_wire = (1u64 << 32) + 1000;
        let mut next_arrival = 0u64;
        let mut cut_observation = None;
        for seq in 0..100u64 {
            let arrived = base + seq * 20_000_000;
            // At a measured cut, supply the first successor as well as the packet
            // being skipped. Both arrived before this tick's 60 ms playout deadline.
            let through = media.adaptation_witness.map_or(seq, |w| {
                let successor = w.start + u64::from(w.count);
                seq.max((successor - first_wire).div_ceil(160))
            });
            assert!(through <= seq + 3, "successor is not due to have arrived");
            while next_arrival <= through {
                let ts = 1000 + 160 * next_arrival as u32;
                let received = base + next_arrival * 20_000_000;
                packet[2..4].copy_from_slice(&(next_arrival as u16).to_be_bytes());
                packet[4..8].copy_from_slice(&ts.to_be_bytes());
                peer.send_to(&packet, remote).unwrap();
                tokio::time::timeout(Duration::from_secs(2), async {
                    while media.receipt((1u64 << 32) + u64::from(ts)).is_none() {
                        assert_eq!(media.receive_packets(received).unwrap(), None);
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                next_arrival += 1;
            }
            if let Some(w) = media.adaptation_witness {
                cut_observation = Some((seq, w.start, w.count, through));
            }

            let proof = media.adaptation_witness;
            let prior = capture.audio.last().copied();
            let resets = capture.resets;
            let gaps = capture.gaps;
            let skew = media
                .wire_end
                .zip(media.emitted_end)
                .map_or(0, |(w, e)| w - e);
            sink.reference_now_ns = arrived + 60_000_000;
            for _ in 0..3 {
                let (result, state, _) = read_source(&mut media, 0, &sink);
                assert_eq!((result, state), (Ok(()), 1));
                if media.pending.is_none() {
                    break;
                }
            }
            assert!(
                media.pending.is_none(),
                "full-credit source retained its successor"
            );
            if let (Some(proof), Some(prior), Some(wire), Some(emitted)) =
                (proof, prior, media.wire_end, media.emitted_end)
                && wire - emitted > skew
            {
                assert_eq!(wire - emitted - skew, u64::from(proof.count));
                assert_eq!((capture.resets, capture.gaps), (resets, gaps));
                let next = capture.audio.last().unwrap();
                assert!(next.original && next.audible);
                assert_eq!(next.start, prior.start + prior.frames as u64);
                assert_eq!(emitted, next.start + next.frames as u64);
                return;
            }
        }
        panic!(
            "expected an admitted successor after a measured native adaptive cut: {cut_observation:?}, wire {:?}, host {:?}, resets {}, gap frames {}",
            media.wire_end, media.emitted_end, capture.resets, capture.gaps
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sip_duplicate_and_late_rtp_cannot_refresh_source_receipts() {
        async fn poll_until(media: &mut Media, now: u64, ready: impl Fn(&Media) -> bool) {
            tokio::time::timeout(Duration::from_secs(2), async {
                while !ready(media) {
                    media.poll(now).unwrap();
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("RTP packet did not reach native jitter at its admission clock");
        }

        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The native fixture provisions the released jitter adapter.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let (peer, mut media) = pcmu_source(&catalog, jitter).await;
        media.set_delays([40, 40, 40]).unwrap();
        let local = media.endpoint.local_addr().unwrap();
        let send = |sequence: u16, timestamp: u32| {
            let mut packet = [0x99; 172];
            packet[..2].copy_from_slice(&[0x80, 0]);
            packet[2..4].copy_from_slice(&sequence.to_be_bytes());
            packet[4..8].copy_from_slice(&timestamp.to_be_bytes());
            packet[8..12].copy_from_slice(&74u32.to_be_bytes());
            assert_eq!(peer.send_to(&packet, local).unwrap(), packet.len());
        };
        let mut capture = SourceCapture {
            credit: usize::MAX,
            ..Default::default()
        };
        let mut sink = capture.sink();
        let arrival = sink.reference_now_ns;
        let start = (1 << 32) + 1000;
        send(1, 1000);
        poll_until(&mut media, arrival, |media| media.receipt(start).is_some()).await;
        let birth = media.receipt(start).unwrap().born;

        send(1, 1000);
        poll_until(&mut media, arrival, |media| {
            media.observe().unwrap().jitter.duplicate_drops == 1
        })
        .await;
        assert_eq!(media.birth_slot, 1);
        assert_eq!(media.receipt(start).unwrap().born, birth);

        sink.reference_now_ns = arrival + 40_000_000;
        assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 1));
        assert_eq!(media.wire_end, Some(start + 160));
        let late_before = media.observe().unwrap().jitter.late_drops;
        send(0, 680);
        poll_until(&mut media, sink.reference_now_ns, |media| {
            media.observe().unwrap().jitter.late_drops > late_before
        })
        .await;
        assert_eq!(media.birth_slot, 1);
        assert!(media.receipt(start - 320).is_none());
        assert!(media.pending.is_none());
        assert_eq!(media.emitted_end, Some(start + 160));

        send(2, 1160);
        poll_until(&mut media, sink.reference_now_ns, |media| {
            media.receipt(start + 160).is_some()
        })
        .await;
        sink.reference_now_ns += 20_000_000;
        assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 1));
        let [first, next] = capture.audio.as_slice() else {
            panic!("expected exactly two original PCM offers");
        };
        assert!(first.original && first.audible && next.original && next.audible);
        assert_eq!((first.start, first.frames, first.born), (start, 160, birth));
        assert_eq!(
            (next.start, next.frames, next.epoch),
            (start + 160, 160, first.epoch)
        );
        assert_eq!(media.emitted_end, Some(start + 320));
        assert_eq!((capture.gaps, capture.resets), (0, 1));

        let epoch = next.epoch;

        // The released jitter owner resynchronizes on its next admission after
        // more than twenty unsuccessful gets. Keep the SIP credit cursor live.
        // Allow the native delay insertion before loss; a fixed ceiling resets the timeline.
        media.set_delays([40, 40, 500]).unwrap();
        let mut misses = 0;
        let mut missing_span = media.observe().unwrap().jitter.missing_span;
        for _ in 0..64 {
            sink.reference_now_ns += 20_000_000;
            let (status, state, _) = read_source(&mut media, 0, &sink);
            assert_eq!((status, state), (Ok(()), 1));
            let observed = media.observe().unwrap().jitter.missing_span;
            if observed > missing_span {
                misses += 1;
                missing_span = observed;
                if misses == 21 {
                    break;
                }
            }
        }
        assert_eq!(misses, 21);
        assert_eq!(media.observe().unwrap().jitter.limit_resets, 0);
        let credited = media.wire_end.unwrap();
        assert_eq!(media.emitted_end, Some(credited));
        let offers = (capture.audio.len(), capture.gaps, capture.resets);

        // A late original arrives two packets behind the already credited
        // cursor. It starts the new jitter timeline on this same socket/SSRC.
        let delayed = credited - 320;
        assert!(media.receipt(delayed).is_none());
        send(3, delayed as u32);
        poll_until(&mut media, sink.reference_now_ns, |m| {
            m.receipt(delayed).is_some()
        })
        .await;
        assert_eq!(media.observe().unwrap().jitter.queued_packets, 1);
        sink.reference_now_ns += 40_000_000;
        assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 0));
        let after_packet = media.observe().unwrap().jitter;
        assert_eq!(
            (after_packet.queued_packets, after_packet.missing_span),
            (0, missing_span)
        );

        // Its missing successor is also wholly inside the credited interval.
        sink.reference_now_ns += 20_000_000;
        assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 0));
        let newly_missing = media.observe().unwrap().jitter.missing_span - missing_span;
        assert!((1..=160).contains(&newly_missing));
        assert_eq!(
            (media.wire_end, media.emitted_end),
            (Some(credited), Some(credited))
        );
        assert_eq!((capture.audio.len(), capture.gaps, capture.resets), offers);

        send(4, credited as u32);
        poll_until(&mut media, sink.reference_now_ns, |m| {
            m.receipt(credited).is_some()
        })
        .await;
        let born = media.receipt(credited).unwrap().born;
        for _ in 0..4 {
            sink.reference_now_ns += 20_000_000;
            let (status, state, _) = read_source(&mut media, 0, &sink);
            assert_eq!((status, state), (Ok(()), 1));
            if capture.audio.len() > offers.0 {
                break;
            }
        }
        let resumed = capture.audio.last().unwrap();
        assert!(resumed.original && resumed.audible);
        assert_eq!(
            (resumed.start, resumed.frames, resumed.born, resumed.epoch),
            (credited, 160, born, epoch)
        );
        assert_eq!(
            (capture.audio.len(), capture.gaps, capture.resets),
            (offers.0 + 1, offers.1, offers.2)
        );
        assert_eq!(
            (media.wire_end, media.emitted_end),
            (Some(credited + 160), Some(credited + 160))
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reordered_pcmu_beyond_receipt_history_becomes_a_gap() {
        const FRAMES: u32 = 80;
        const TICK_NS: u64 = 10_000_000;
        const INITIAL_TIMESTAMP: u32 = 1000;
        const LOOKAHEAD: u32 = 4;
        const EARLY: u32 = 65;

        fn timestamp(index: u32) -> u32 {
            INITIAL_TIMESTAMP + index * FRAMES
        }

        fn wire_start(index: u32) -> u64 {
            (1 << 32) + u64::from(timestamp(index))
        }

        async fn admit(media: &mut Media, peer: &UdpSocket, index: u32, now: u64) {
            let mut packet = [0x99; 12 + FRAMES as usize];
            packet[..2].copy_from_slice(&[0x80, 0]);
            packet[2..4].copy_from_slice(&(index as u16 + 1).to_be_bytes());
            packet[4..8].copy_from_slice(&timestamp(index).to_be_bytes());
            packet[8..12].copy_from_slice(&74u32.to_be_bytes());
            assert_eq!(
                peer.send_to(&packet, media.endpoint.local_addr().unwrap())
                    .unwrap(),
                packet.len()
            );
            tokio::time::timeout(Duration::from_secs(2), async {
                while media.receipt(wire_start(index)).is_none() {
                    media.poll(now).unwrap();
                    assert!(media.pending.is_none(), "admit before the playout turn");
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("loopback RTP did not reach the released jitter provider");
        }

        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The native fixture provisions the released jitter adapter.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let (peer, mut media) = pcmu_source(&catalog, jitter).await;
        media.set_delays([40, 40, 40]).unwrap();

        let mut capture = SourceCapture {
            credit: usize::MAX,
            ..Default::default()
        };
        let mut sink = capture.sink();
        let arrival = sink.reference_now_ns;
        let mut play = |media: &mut Media, tick| {
            sink.reference_now_ns = arrival + u64::from(tick) * TICK_NS;
            assert_eq!(read_source(media, 0, &sink), (Ok(()), 1, 1));
        };

        admit(&mut media, &peer, 0, arrival).await;
        admit(&mut media, &peer, EARLY, arrival).await;
        assert!(media.receipt(wire_start(EARLY)).is_some());

        // One early datagram remains queued while the preceding in-order
        // packets enter and leave the jitter buffer at normal PCMU cadence.
        for index in 1..=EARLY + 1 {
            if index != EARLY {
                let now = arrival + u64::from(index) * TICK_NS - 1;
                admit(&mut media, &peer, index, now).await;
            }
            if index >= LOOKAHEAD {
                play(&mut media, index);
            }
        }

        for tick in EARLY + 2..EARLY + LOOKAHEAD {
            play(&mut media, tick);
        }
        assert!(media.receipt(wire_start(EARLY)).is_none());
        assert_eq!(media.observe().unwrap().jitter.queued_packets, 2);
        assert_eq!(media.wire_end, Some(wire_start(EARLY)));
        assert_eq!(capture.audio.len(), EARLY as usize);
        assert_eq!((capture.gaps, capture.resets), (0, 1));
        let survivor_receipt = media.receipt(wire_start(EARLY + 1)).unwrap().born;

        play(&mut media, EARLY + LOOKAHEAD);
        assert_eq!(capture.audio.len(), EARLY as usize);
        assert_eq!((capture.gaps, capture.resets), (FRAMES, 2));
        assert_eq!(media.emitted_end, Some(wire_start(EARLY + 1)));
        assert_eq!(media.last_birth, None);

        play(&mut media, EARLY + 1 + LOOKAHEAD);
        let survivor = capture.audio.last().unwrap();
        assert!(survivor.original && survivor.audible);
        assert_eq!(
            (
                survivor.start,
                survivor.frames,
                survivor.epoch,
                survivor.born
            ),
            (wire_start(EARLY + 1), FRAMES as usize, 7, survivor_receipt)
        );
        assert_eq!(capture.audio.len(), EARLY as usize + 1);
        assert_eq!((capture.gaps, capture.resets), (FRAMES, 2));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sip_skipped_prefix_and_missing_packet_retire_concealment_until_original_audio() {
        check_after_native_skip(Successor::Missing).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_packet_spanning_a_native_cut_credits_only_its_audible_suffix() {
        check_after_native_skip(Successor::Spanning).await;
        check_after_native_skip(Successor::InspectSpanning).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_real_loss_beyond_a_native_cut_remains_a_counted_gap() {
        check_after_native_skip(Successor::AfterLoss).await;
    }

    enum Successor {
        Missing,
        Spanning,
        InspectSpanning,
        AfterLoss,
    }

    async fn check_after_native_skip(successor: Successor) {
        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The fixture uses the released jitter provider from the native SDK.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let (peer, mut media) = pcmu_source(&catalog, jitter).await;
        media.set_delays([10, 30, 100]).unwrap();
        async fn admit(
            media: &mut Media,
            peer: &UdpSocket,
            sequence: u16,
            timestamp: u32,
            now: u64,
        ) {
            let mut packet = [0x99; 12 + 240];
            packet[..2].copy_from_slice(&[0x80, 0]);
            packet[2..4].copy_from_slice(&sequence.to_be_bytes());
            packet[4..8].copy_from_slice(&timestamp.to_be_bytes());
            packet[8..12].copy_from_slice(&74u32.to_be_bytes());
            let local = media.endpoint.local_addr().unwrap();
            assert_eq!(peer.send_to(&packet, local).unwrap(), packet.len());
            // Tokio may have the socket cached unreadable. Keep arrival and
            // release clocks separate until the real packet has been admitted.
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    media.poll(now).unwrap();
                    if media.receipt((1 << 32) + u64::from(timestamp)).is_some() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("RTP datagram was not admitted before the simulated release");
            assert!(media.pending.is_none());
        }
        let mut capture = SourceCapture {
            credit: usize::MAX,
            ..Default::default()
        };
        let mut sink = capture.sink();
        let mut now = sink.reference_now_ns;
        let mut read = |media: &mut Media, now| {
            sink.reference_now_ns = now;
            let (result, state, progress) = read_source(media, 0, &sink);
            assert_eq!((result, state), (Ok(()), 1));
            progress
        };

        // One real 30-ms PCMU packet per turn. The controlled sink clock gives
        // the provider enough lead to reduce its delay while the queue is empty
        // immediately after every release. No sleep or assumed adjustment ordinal.
        let mut sequence = 0u16;
        let (skipped, previous) = loop {
            sequence += 1;
            assert!(
                sequence <= 100,
                "native jitter must reduce the primed 30-ms delay"
            );
            admit(
                &mut media,
                &peer,
                sequence,
                1000 + u32::from(sequence - 1) * 240,
                now,
            )
            .await;
            now += 30_000_000;
            assert_eq!(read(&mut media, now), 1);
            let previous = *capture.audio.last().unwrap();
            assert!(previous.original && previous.audible);
            let skipped = media.observe().unwrap().jitter.skipped_span;
            if skipped != 0 {
                break (skipped, previous);
            }
        };
        assert_eq!(capture.gaps, 0);
        assert_eq!(media.last_birth, Some(previous.born));

        if matches!(successor, Successor::AfterLoss) {
            let start = previous.start + previous.frames as u64;
            let witness = media
                .adaptation_witness
                .expect("completed native source cut");
            assert_eq!((witness.start, u64::from(witness.count)), (start, skipped));
            // One lost packet covers the skipped interval plus 5 ms. The next
            // real packet starts 40 samples beyond the native playout cursor.
            let gap = skipped + 40;
            let next_start = start + gap;
            let offers = capture.audio.len();
            admit(&mut media, &peer, sequence + 2, next_start as u32, now).await;
            let born = media.receipt(next_start).unwrap().born;
            now += 30_000_000;
            assert_eq!(read(&mut media, now), 1);
            assert_eq!(u64::from(capture.gaps), gap);
            assert_eq!((capture.audio.len(), capture.resets), (offers, 2));
            assert_eq!(media.last_birth, None);
            let Some(Pending::Audio {
                decode: Some((bytes, _)),
                count,
                ..
            }) = media.pending
            else {
                panic!("the successor must remain pending after its gap is credited");
            };
            assert!(!media.can_bridge_audio(bytes, count as u32));
            assert_eq!(
                (media.wire_end, media.emitted_end),
                (Some(next_start), Some(next_start))
            );
            assert_eq!(read(&mut media, now), 1);
            let next = capture.audio.last().unwrap();
            assert!(next.original && next.audible);
            assert_eq!(
                (next.start, next.frames, next.born, next.epoch),
                (next_start, 240, born, previous.epoch)
            );
            assert_eq!(capture.audio.len(), offers + 1);
            assert_eq!((u64::from(capture.gaps), capture.resets), (gap, 2));
            let status = media.observe().unwrap();
            assert_eq!((status.native_plc_frames, status.fallback_frames), (0, 0));
            return;
        }

        if matches!(successor, Successor::Spanning | Successor::InspectSpanning) {
            let start = previous.start + previous.frames as u64;
            let witness = media
                .adaptation_witness
                .expect("completed native source cut");
            assert_eq!((witness.start, u64::from(witness.count)), (start, skipped));
            assert!(skipped < 240, "the admitted 30 ms packet must span the cut");
            // The native cursor is already inside the next contiguous 30 ms packet.
            // Offer the genuine suffix at its original birth on the continuous host clock.
            let receipt = media.receipt(start).map(|r| r.born);
            assert!(receipt.is_none());
            assert!(!witness.proves_received_prefix(receipt, witness.count));
            admit(&mut media, &peer, sequence + 1, start as u32, now).await;
            let receipt = media.receipt(start).unwrap();
            let born = receipt.born;
            assert!(witness.proves_received_prefix(Some(born), witness.count));
            if matches!(successor, Successor::InspectSpanning) {
                let now = now + 30_000_000;
                let quantum = media.packet_frames();
                let witness = media
                    .adaptation_witness
                    .expect("accepted successor retains its cut");
                let before = Counters::read(&media.jitter);
                let decision = media.jitter.get(now, quantum, &mut media.packet).unwrap();
                assert!(witness.survives_read(before, || Counters::read(&media.jitter)));
                assert_eq!(decision.kind, Kind::Packet);
                assert_eq!(
                    (decision.timestamp, decision.span, decision.length),
                    (start, 240, 240)
                );
                assert_eq!(decision.start_offset, -(skipped as i32));
                assert!(media.can_bridge_cut(Some(witness), &decision));
                // Keep the actual wire data and cut, and substitute the local
                // 20 ms quantum for the independently reported source extent.
                assert_eq!(quantum, 160);
                let mismatched = Decision {
                    span: quantum,
                    ..decision
                };
                assert!(!media.can_bridge_cut(Some(witness), &mismatched));
                media.jitter.advance(now, 0).unwrap();
                return;
            }
            // PCMU uses one byte per sample. The peer sent 30 ms; the local
            // 20 ms output quantum cannot stand in for its received frame count.
            let frames = receipt.frames.get();
            let bytes = frames as usize;
            assert!(media.can_bridge_audio(bytes, frames));
            assert!(!media.can_bridge_audio(bytes, media.packet_frames()));
            assert_eq!(read(&mut media, now + 30_000_000), 1);
            let next = capture.audio.last().unwrap();
            assert!(next.original && next.audible);
            assert_eq!(
                (next.start, next.frames, next.born, next.epoch),
                (start, 240 - skipped as usize, born, previous.epoch)
            );
            assert_eq!(media.wire_end, Some(start + 240));
            assert_eq!(media.emitted_end, Some(start + 240 - skipped));
            assert_eq!((capture.gaps, capture.resets), (0, 1));
            let status = media.observe().unwrap();
            assert_eq!((status.native_plc_frames, status.fallback_frames), (0, 0));
            return;
        }

        // Withhold the next RTP packet. Native jitter has advanced past the
        // last credited original; its miss and the skipped prefix form one gap.
        let gap_start = previous.start + previous.frames as u64;
        let audio_count = capture.audio.len();
        now += 30_000_000;
        assert_eq!(read(&mut media, now), 1);
        let status = media.observe().unwrap();
        assert!(status.jitter.missing_span > 0);
        let gap_frames = skipped + status.jitter.missing_span;
        assert_eq!(u64::from(capture.gaps), gap_frames);
        assert_eq!(capture.audio.len(), audio_count);
        assert_eq!((status.native_plc_frames, status.fallback_frames), (0, 0));
        assert_eq!(media.last_birth, None);

        let next_start = gap_start + gap_frames;
        admit(&mut media, &peer, sequence + 2, next_start as u32, now).await;
        now += 30_000_000;
        assert_eq!(read(&mut media, now), 1);
        let successor = *capture.audio.last().unwrap();
        assert!(successor.original && successor.audible);
        assert_eq!((successor.start, successor.frames), (next_start, 240));
        assert_eq!(successor.epoch, previous.epoch);
        assert!(successor.born > previous.born);
        assert_eq!(media.last_birth, Some(successor.born));
        assert_eq!(capture.audio.len(), audio_count + 1);
        assert_eq!(u64::from(capture.gaps), gap_frames);
        assert_eq!(capture.resets, 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn partial_ilbc_loss_keeps_its_gap_until_the_consumer_accepts_it() {
        #[derive(Default)]
        struct Capture {
            gaps: Vec<(u64, u32)>,
            audio_offers: usize,
            credit: u32,
        }

        unsafe extern "C" fn gap(context: *mut std::ffi::c_void, start: u64, frames: u32) -> u32 {
            let capture = unsafe { &mut *context.cast::<Capture>() };
            capture.gaps.push((start, frames));
            capture.credit.min(frames)
        }

        unsafe extern "C" fn audio(
            context: *mut std::ffi::c_void,
            _: u64,
            _: *const f32,
            _: usize,
            _: u32,
            _: *const abi::rptadv_source_birth_v1,
        ) -> usize {
            let capture = unsafe { &mut *context.cast::<Capture>() };
            capture.audio_offers += 1;
            0
        }

        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let remote = peer.local_addr().unwrap();
        let catalog = Arc::new(super::super::codec::load_catalog().unwrap());
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let offer = Offer::new(remote, 74, catalog).await.unwrap();
        let answer = MediaDescription {
            remote,
            codec: super::super::media::AudioProfile::Ilbc30,
            receive_payload: 100,
            send_payload: 100,
            telephone_events: [None, None],
        };
        let mut media = offer
            .accept_description(answer, jitter, [20, 40, 100])
            .await
            .unwrap();
        // A partial loss after an original packet is smaller than the native 240-frame PLC unit.
        media.last_birth = Some(1_000_000_000);
        let mut capture = Capture::default();
        let mut sink: abi::rptadv_peer_source_sink_v1 = unsafe { std::mem::zeroed() };
        sink.context = std::ptr::from_mut(&mut capture).cast();
        sink.host_clock_epoch = 1;
        sink.audio_timed = Some(audio);
        sink.gap = Some(gap);
        for (credit, start, requested, accepted) in
            [(0, 960, 160, 0), (40, 960, 160, 40), (160, 1000, 120, 120)]
        {
            capture.credit = credit;
            assert_eq!(media.read_loss(&sink, start, requested), Ok(accepted));
            assert_eq!(media.fallback_frames, 160);
            assert_eq!(media.native_plc_frames, 0);
        }
        assert_eq!(capture.gaps, [(960, 160), (960, 160), (1000, 120)]);
        assert_eq!(capture.audio_offers, 0);
        assert!(media.loss.is_none());

        unsafe extern "C" fn counted_gap(
            context: *mut std::ffi::c_void,
            _: u64,
            frames: u32,
        ) -> u32 {
            let capture = unsafe { &mut *context.cast::<SourceCapture>() };
            capture.gaps += frames;
            if capture.overcredit {
                frames + 1
            } else {
                frames.min(capture.credit as u32)
            }
        }

        // The next partial iLBC gap is offered through the normal source boundary.
        // Keep the exact accepted prefix if the consumer overcredits the retry.
        media.pending = Some(Pending::Gap {
            start: 1120,
            count: 160,
        });
        let mut callback = SourceCapture {
            credit: 40,
            ..Default::default()
        };
        let mut sink = callback.sink();
        sink.gap = Some(counted_gap);
        assert_eq!(read_source(&mut media, 0, &sink), (Ok(()), 1, 2));
        assert_eq!(
            (media.wire_end, media.emitted_end),
            (Some(1160), Some(1160))
        );
        callback.overcredit = true;
        let terminal = (Err(MediaError::SourceContract), 3, 0);
        assert_eq!(read_source(&mut media, 0, &sink), terminal);
        callback.overcredit = false;
        assert_eq!(read_source(&mut media, 0, &sink), terminal);
        assert_eq!(
            (media.wire_end, media.emitted_end),
            (Some(1160), Some(1160))
        );
        assert_eq!(callback.gaps, 160 + 120);
        assert!(callback.audio.is_empty());
        assert_eq!((media.fallback_frames, media.native_plc_frames), (320, 0));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn missing_ilbc_packet_preserves_timed_concealment_and_resumes_original_audio() {
        #[derive(Debug, PartialEq)]
        struct OfferedAudio {
            start: u64,
            receipt: Option<(u64, u64)>,
            pcm: Vec<f32>,
        }

        struct Block {
            start: u64,
            frames: usize,
            concealed: bool,
            receipt: Option<(u64, u64)>,
            audible: bool,
        }

        #[derive(Default)]
        struct Capture {
            blocks: Vec<Block>,
            gaps: Vec<(u64, u32)>,
            originals: Vec<OfferedAudio>,
            concealment: Vec<OfferedAudio>,
        }

        unsafe extern "C" fn audio(
            context: *mut std::ffi::c_void,
            start: u64,
            pcm: *const f32,
            frames: usize,
            concealed: u32,
            birth: *const abi::rptadv_source_birth_v1,
        ) -> usize {
            // The synchronous reader supplies this test's capture and valid PCM.
            let capture = unsafe { &mut *context.cast::<Capture>() };
            let samples = unsafe { std::slice::from_raw_parts(pcm, frames) };
            let receipt =
                unsafe { birth.as_ref() }.map(|birth| (birth.born_ns, birth.host_clock_epoch));
            let offers = if concealed != 0 {
                Some(&mut capture.concealment)
            } else if capture.originals.len() < 3 {
                Some(&mut capture.originals)
            } else {
                None
            };
            let accepted = if let Some(offers) = offers {
                let index = offers.len();
                offers.push(OfferedAudio {
                    start,
                    receipt,
                    pcm: samples.to_vec(),
                });
                // Refuse the first original offer, then accept both frames in prefixes.
                match (concealed != 0, index) {
                    (false, 0) => 0,
                    (false, 1) | (true, 0) => frames.min(120),
                    _ => frames,
                }
            } else {
                frames
            };
            if accepted == 0 {
                return 0;
            }
            capture.blocks.push(Block {
                start,
                frames: accepted,
                concealed: concealed != 0,
                receipt,
                audible: samples[..accepted].iter().any(|sample| sample.abs() > 0.01),
            });
            accepted
        }

        unsafe extern "C" fn gap(context: *mut std::ffi::c_void, start: u64, frames: u32) -> u32 {
            unsafe { (*context.cast::<Capture>()).gaps.push((start, frames)) };
            frames
        }

        unsafe extern "C" fn digit(_: *mut std::ffi::c_void, _: u32) -> i32 {
            0
        }

        unsafe extern "C" fn discontinuity(_: *mut std::ffi::c_void) -> i32 {
            0
        }

        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = peer.local_addr().unwrap().port();
        let offer = format!(
            "v=0\r\no=fixture 1 1 IN IP4 127.0.0.1\r\ns=fixture\r\nc=IN IP4 127.0.0.1\r\n\
             t=0 0\r\nm=audio {port} RTP/AVP 100\r\na=rtpmap:100 iLBC/8000\r\n\
             a=fmtp:100 mode=30\r\na=ptime:30\r\na=sendrecv\r\n"
        );
        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let mut media = Media::new(offer.as_bytes(), 74, jitter, [90, 90, 150], &catalog)
            .await
            .unwrap();
        let local = ("127.0.0.1", media.endpoint.local_addr().unwrap().port());
        let mut encoder =
            AudioCodec::from_catalog(&catalog, super::super::media::AudioProfile::Ilbc30).unwrap();
        let samples: [f32; 240] =
            std::array::from_fn(|index| if index % 20 < 10 { 0.25 } else { -0.25 });
        let mut packet = [0u8; 62];
        packet[..2].copy_from_slice(&[0x80, 100]);
        packet[8..12].copy_from_slice(&74u32.to_be_bytes());

        let mut capture = Capture::default();
        let mut sink = abi::rptadv_peer_source_sink_v1 {
            struct_size: size_of::<abi::rptadv_peer_source_sink_v1>() as u32,
            abi_version: 1,
            context: std::ptr::from_mut(&mut capture).cast(),
            host_clock_epoch: 7,
            audio_timed: Some(audio),
            gap: Some(gap),
            digit: Some(digit),
            source_discontinuity: Some(discontinuity),
            ..unsafe { std::mem::zeroed() }
        };
        const EMPTY_AFTER_ORIGINAL: u16 = 16;
        let mut first = None;
        for sequence in 1..=24u16 {
            packet[2..4].copy_from_slice(&sequence.to_be_bytes());
            packet[4..8].copy_from_slice(&(u32::from(sequence) * 240).to_be_bytes());
            let mut encoded = unsafe { std::mem::zeroed() };
            assert_eq!(
                encoder.prepare(&samples, &mut packet[12..], 0, &mut encoded),
                0
            );
            assert_eq!(encoded.encoded_bytes, 50);
            if matches!(sequence, 1 | EMPTY_AFTER_ORIGINAL) {
                // RFC 3951's empty-frame indicator preserves the complete 50-byte unit.
                packet[61] |= 1;
            }
            if sequence == 1 {
                first = Some(packet);
                continue;
            }
            // Keep the encoder, RTP timestamp and source continuous across one loss.
            if sequence != 13 {
                assert_eq!(peer.send_to(&packet, local).unwrap(), packet.len());
            }
            if let Some(earlier) = first.take() {
                // Reorder the first two packets before the initial playout deadline.
                assert_eq!(peer.send_to(&earlier, local).unwrap(), earlier.len());
            }
            let due = Instant::now() + Duration::from_millis(30);
            loop {
                sink.reference_now_ns = crate::frontend::monotonic_ns();
                let mut output = unsafe { std::mem::zeroed() };
                unsafe { media.read(0, &sink, &mut output) }.unwrap();
                if Instant::now() >= due {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        let observed = media.observe().unwrap();
        assert_eq!(observed.native_plc_frames, 240);
        assert_eq!(observed.decode_recovery_frames, 480);
        assert_eq!(observed.fallback_frames, 240);
        let first_start = (1u64 << 32) + 240;
        assert_eq!(capture.gaps, [(first_start, 240)]);
        let [blocked, retried, original_tail] = capture.originals.as_slice() else {
            panic!("expected an original block, an identical retry and its retained suffix");
        };
        let [concealed, concealed_tail, recovered] = capture.concealment.as_slice() else {
            panic!("expected retained packet-loss PLC and one decoded empty frame");
        };
        assert_eq!(blocked, retried);
        assert_eq!(
            blocked.start,
            first_start + 240,
            "the earlier empty RTP packet must precede this original frame"
        );
        for (full, suffix) in [(retried, original_tail), (concealed, concealed_tail)] {
            assert_eq!((full.pcm.len(), suffix.pcm.len()), (240, 120));
            assert_eq!(suffix.start, full.start + 120);
            assert_eq!(suffix.receipt, full.receipt);
            assert_eq!(suffix.pcm, full.pcm[120..]);
        }
        let surrounding = capture
            .blocks
            .windows(4)
            .find(|blocks| {
                !blocks[0].concealed
                    && blocks[1].concealed
                    && blocks[2].concealed
                    && !blocks[3].concealed
            })
            .expect("genuine RTP must precede and follow the concealed unit");
        let [before, missed, tail, after] = surrounding else {
            unreachable!()
        };
        let (before_birth, epoch) = before.receipt.unwrap();
        let (after_birth, after_epoch) = after.receipt.unwrap();
        assert!(before.audible && after.audible);
        assert_eq!((missed.frames, tail.frames), (120, 120));
        assert_eq!(missed.start, before.start + before.frames as u64);
        assert_eq!(tail.start, missed.start + missed.frames as u64);
        assert_eq!(after.start, tail.start + tail.frames as u64);
        assert_eq!((epoch, after_epoch), (7, 7));
        assert_eq!(missed.receipt, before.receipt);
        assert_eq!(tail.receipt, before.receipt);
        assert!(before_birth > 0 && after_birth > 0);

        let recovered_start = (1u64 << 32) + u64::from(EMPTY_AFTER_ORIGINAL) * 240;
        assert_eq!(
            (recovered.start, recovered.pcm.len()),
            (recovered_start, 240)
        );
        let [prior, marked, successor] = capture
            .blocks
            .windows(3)
            .find(|blocks| blocks[1].start == recovered_start)
            .expect("original speech must surround the decoded empty frame")
        else {
            unreachable!()
        };
        assert!(!prior.concealed && marked.concealed && !successor.concealed);
        assert!(prior.audible && successor.audible);
        assert_eq!(recovered.receipt, prior.receipt);
        assert_eq!(successor.start, recovered_start + 240);
    }

    #[test]
    fn genuine_provisional_pcm_survives_240_ms_jitter_and_the_answer_cuts_pending_audio() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
            let remote = peer.local_addr().unwrap();
            let catalog = Arc::new(super::super::codec::load_catalog().unwrap());
            let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
                .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
            let jitter =
                unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
            let offer = Offer::new(remote, 74, catalog).await.unwrap();
            let local = offer.endpoint.local_addr().unwrap();
            let answer = MediaDescription {
                remote,
                codec: super::super::media::AudioProfile::Mulaw,
                receive_payload: 0,
                send_payload: 0,
                telephone_events: [None, None],
            };
            let mut media = offer
                .accept_description(answer, jitter, [240, 240, 300])
                .await
                .unwrap();
            let progress = crate::progress::Progress::default();
            progress.observe(true, false, 0);
            assert_eq!(
                media.read_progress_at(&progress, 0),
                Err(MediaError::SourceContract)
            );
            assert!(media.host_epoch.is_none());
            let mut input = [0x99u8; 172];
            input[..2].copy_from_slice(&[0x80, 0]);
            input[8..12].copy_from_slice(&74u32.to_be_bytes());
            let mut heard = false;
            let mut samples = [0.0; 160];
            let start = Instant::now();
            for n in 0..45u16 {
                input[2..4].copy_from_slice(&n.to_be_bytes());
                input[4..8].copy_from_slice(&(u32::from(n) * 160).to_be_bytes());
                peer.send_to(&input, local).unwrap();
                media.read_progress(&progress).unwrap();
                let (ring, status, frames, rate) =
                    unsafe { progress.copy(samples.as_mut_ptr(), 160) };
                if frames != 0 {
                    heard |= (ring, status, rate) == (0, 0, 8000)
                        && samples[..frames].iter().any(|sample| sample.abs() > 0.01);
                }
                tokio::time::sleep_until(
                    (start + Duration::from_millis(20 * u64::from(n + 1))).into(),
                )
                .await;
            }
            progress.observe(false, true, 200);
            media.finish_provisional().unwrap();
            let final_result = unsafe { progress.copy(samples.as_mut_ptr(), 160) };
            assert_eq!(final_result, (0, 200, 0, 0));
            assert!(
                media.host_epoch.is_none() && media.discontinuity && media.last_birth.is_none()
            );
            assert!(
                heard,
                "configured 240 ms jitter must deliver genuine early PCMU"
            );
            // The offer socket remains receive-only throughout provisional playout.
            peer.set_nonblocking(true).unwrap();
            let mut received = [0u8; 2048];
            let preanswer_quiet = matches!(peer.recv_from(&mut received),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock);
            assert_eq!(media.endpoint.local_addr().unwrap(), local);
            // Drive the established descriptor's source path with a different host epoch
            // and opposite PCMU polarity on that same socket. A carried-over original
            // or decoder history would expose the positive pre-answer marker here.
            let established = crate::progress::Progress::default();
            input[12..].fill(0x19);
            let mut fresh = false;
            let mut stale = false;
            let start = Instant::now();
            for n in 45..90u16 {
                input[2..4].copy_from_slice(&n.to_be_bytes());
                input[4..8].copy_from_slice(&(u32::from(n) * 160).to_be_bytes());
                peer.send_to(&input, local).unwrap();
                let now = crate::frontend::monotonic_ns();
                let mut sink = established.sink(8000, now);
                sink.host_clock_epoch = 7;
                let mut result = unsafe { std::mem::zeroed() };
                unsafe { media.read(0, &sink, &mut result) }.unwrap();
                let (_, _, count, _) = unsafe { established.copy(samples.as_mut_ptr(), 160) };
                stale |= samples[..count].iter().any(|&sample| sample > 0.01);
                fresh |= samples[..count].iter().any(|&sample| sample < -0.01);
                tokio::time::sleep_until(
                    (start + Duration::from_millis(20 * u64::from(n - 44))).into(),
                )
                .await;
            }
            assert_eq!(media.host_epoch, Some(7));
            assert!(
                preanswer_quiet && fresh && !stale,
                "same socket must send no early uplink and yield fresh established originals"
            );
        });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_final_answer_cannot_change_unprepared_provisional_media() {
        let early = UdpSocket::bind("127.0.0.1:0").unwrap();
        let final_media = UdpSocket::bind("127.0.0.1:0").unwrap();
        let remote = early.local_addr().unwrap();
        let provisional = MediaDescription {
            remote,
            codec: super::super::media::AudioProfile::Mulaw,
            receive_payload: 0,
            send_payload: 0,
            telephone_events: [None, None],
        };
        let final_address = final_media.local_addr().unwrap();
        let final_answer = provisional.answer(final_address, 74).unwrap();
        let catalog = Arc::new(super::super::codec::load_catalog().unwrap());
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();

        // The reactor can collect both answers before preparing early media.
        let offer = Offer::new(remote, 74, Arc::clone(&catalog)).await.unwrap();
        assert!(matches!(
            offer
                .accept(
                    &final_answer,
                    Some(&provisional),
                    Arc::clone(&jitter),
                    [20, 40, 100]
                )
                .await,
            Err(MediaError::UnsupportedDescription)
        ));
        let offer = Offer::new(remote, 75, catalog).await.unwrap();
        let matching = provisional.answer(remote, 74).unwrap();
        let media = offer
            .accept(&matching, Some(&provisional), jitter, [20, 40, 100])
            .await
            .unwrap();
        assert_eq!((media.pcm_rate(), media.packet_frames()), (8_000, 160));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn incoming_g722_keeps_pcm_and_rtp_clocks_separate_after_local_reset() {
        use webrtc_util::marshal::Unmarshal;

        async fn receive(peer: &tokio::net::UdpSocket) -> (rtp::header::Header, Vec<u8>) {
            let mut wire = [0; 2048];
            let (length, _) =
                tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut wire))
                    .await
                    .expect("timed-out receiving the negotiated RTP")
                    .unwrap();
            let mut payload = &wire[..length];
            let header = rtp::header::Header::unmarshal(&mut payload).unwrap();
            (header, payload.to_vec())
        }

        let (peer, family, host) = match tokio::net::UdpSocket::bind("[::1]:0").await {
            Ok(peer) => (peer, "IP6", "::1"),
            Err(error)
                if error.kind() == std::io::ErrorKind::AddrNotAvailable
                    || error.raw_os_error() == Some(libc::EAFNOSUPPORT) =>
            {
                let peer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
                (peer, "IP4", "127.0.0.1")
            }
            Err(error) => panic!("private G.722 loopback bind failed: {error}"),
        };
        eprintln!("Testing incoming G.722 on {family} loopback");
        let port = peer.local_addr().unwrap().port();
        let offer = format!(
            "v=0\r\no=peer 1 1 IN {family} {host}\r\ns=loopback\r\nc=IN {family} {host}\r\nt=0 0\r\n\
             m=audio {port} RTP/AVP 9 101\r\na=rtpmap:9 G722/8000\r\n\
             a=rtpmap:101 telephone-event/8000\r\na=fmtp:101 0-15\r\n"
        );
        let catalog = super::super::codec::load_catalog().unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: the native fixture loads the released jitter ABI.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let mut media = Media::new(offer.as_bytes(), 74, jitter, [20, 40, 80], &catalog)
            .await
            .unwrap();
        assert_eq!((media.pcm_rate(), media.packet_frames()), (16_000, 320));
        assert_eq!(media.packet_bytes(), 160);

        let mut packet = [0x55; 160];
        // SAFETY: the codec result is a sized C record with integer fields.
        let mut encoded: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
        encoded.struct_size = size_of::<abi::rptadv_codec_encode_result_v1>() as u32;
        // A negotiated receive socket has no outbound epoch until the host starts it.
        assert_eq!(
            media.prepare(&[0.25; 320], &mut packet, 0, &mut encoded),
            -1
        );
        assert_eq!((encoded.source_frames, encoded.encoded_bytes), (0, 0));
        assert_eq!(packet, [0x55; 160]);
        assert_eq!(
            media.send(&packet, 160, media.elapsed_ms() + 200),
            Err(MediaError::Retired)
        );
        let mut datagram = [0; 256];
        assert!(
            matches!(peer.try_recv_from(&mut datagram), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
        );

        media.reset().unwrap();
        assert_eq!(media.prepare(&[0.25; 320], &mut packet, 0, &mut encoded), 0);
        let expired = media.elapsed_ms();
        assert_eq!(media.send(&packet, 180, expired).unwrap(), 2);
        media.reset().unwrap();

        for (timestamp_ms, marker) in [(200, true), (220, false)] {
            assert_eq!(media.prepare(&[0.25; 320], &mut packet, 0, &mut encoded), 0);
            assert_eq!((encoded.source_frames, encoded.encoded_bytes), (320, 160));
            let deadline = media.elapsed_ms() + 200;
            loop {
                match media.send(&packet, timestamp_ms, deadline).unwrap() {
                    0 => break,
                    1 => tokio::task::yield_now().await,
                    result => panic!("fresh G.722 playback returned {result}"),
                }
            }
            let (header, payload) = receive(&peer).await;
            assert_eq!(header.payload_type, 9);
            assert_eq!(header.timestamp, timestamp_ms * 8);
            assert_eq!(header.marker, marker);
            assert_eq!(payload, packet);
        }

        assert_eq!(media.send_digit(b'#'), 0);
        let control = async {
            loop {
                // SAFETY: the result is a sized C record with integer fields.
                let mut result = unsafe { std::mem::zeroed() };
                // SAFETY: a null sink explicitly requests a control-only turn.
                unsafe { media.read(0, std::ptr::null(), &mut result) }.unwrap();
                tokio::task::yield_now().await;
            }
        };
        let (header, payload) = tokio::select! {
            packet = receive(&peer) => packet,
            _ = control => unreachable!(),
        };
        assert_eq!(header.payload_type, 101);
        assert!(header.marker);
        assert_eq!(payload, [11, 12, 0, 160]);
    }
}

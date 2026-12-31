//! Single-owner media conversion, source-clock timestamps, and bounded retry storage.
use super::{egress::Egress, source_clock::SourceClock};
use crate::{
    Error,
    services::PeerIo,
    status_meter::{Quality, Reader, Span, Tap},
};
use rpt_advanced_core::{
    audio::{AudioSpan, LinkAudioConsumer},
    runtime::GenerationWork,
};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

const BLOCK: usize = 960;
const AGE_NS: u64 = 200_000_000;
const BLOCK_NS: u64 = 20_000_000;

/// Connection-lifetime egress counters; observations may straddle an owner turn.
pub struct EgressObservation {
    /// Prepared packets accepted by the provider, not necessarily sent yet.
    pub accepted: u64,
    /// Uncommitted send attempts rejected by backpressure.
    pub blocked: u64,
    /// Expired media duration expressed at the 48 kHz native rate.
    pub expired_native_samples: u64,
    /// Newest samples rejected by the bounded native queue.
    pub rejected_native_samples: u64,
    /// Maximum observed oldest queued or pending media age.
    pub maximum_queue_age_ns: u64,
    /// Accepted packet age histogram: integer milliseconds, final bucket >=200 ms.
    pub send_age_ms: [u64; 201],
}
pub(super) struct EgressStatistics {
    accepted: AtomicU64,
    blocked: AtomicU64,
    expired: AtomicU64,
    rejected: AtomicU64,
    queue_age: AtomicU64,
    ages: [AtomicU64; 201],
}
impl EgressStatistics {
    fn new() -> Self {
        Self {
            accepted: 0.into(),
            blocked: 0.into(),
            expired: 0.into(),
            rejected: 0.into(),
            queue_age: 0.into(),
            ages: std::array::from_fn(|_| 0.into()),
        }
    }
    pub(super) fn snapshot(&self) -> EgressObservation {
        EgressObservation {
            accepted: self.accepted.load(Ordering::Relaxed),
            blocked: self.blocked.load(Ordering::Relaxed),
            expired_native_samples: self.expired.load(Ordering::Relaxed),
            rejected_native_samples: self.rejected.load(Ordering::Relaxed),
            maximum_queue_age_ns: self.queue_age.load(Ordering::Relaxed),
            send_age_ms: self.ages.each_ref().map(|age| age.load(Ordering::Relaxed)),
        }
    }
}

struct Pending {
    bytes: usize,
    frames: u32,
    source_frames: u32,
    timestamp: u32,
    end_timestamp: u32,
    expires: u64,
    deadline: Option<u32>,
    stream: u64,
}
struct Conversion {
    span: AudioSpan,
    next: u64,
    output_samples: u64,
    born_ns: u64,
    drained: bool,
}
impl Conversion {
    fn source_ns(&self, rate: u32) -> u128 {
        source_ns(self.span.source_start)
            + u128::from(self.output_samples) * 1_000_000_000 / u128::from(rate)
    }
}
struct Anchor {
    stream: u64,
    source_ns: u128,
    call_ms: u32,
}
struct EncoderClock {
    graph_generation: u64,
    stream: u64,
    origin_ns: u128,
    born_ns: u64,
    wire_frames: u64,
    source_end: u64,
    input_frames: u64,
    drained: bool,
}

struct MeterWriters {
    mixed: Tap,
    codec: Option<Tap>,
}

/// One prepared packet at most; provider-committed reliable packets belong to IAX.
pub(super) struct Outbound {
    pub(super) statistics: Arc<EgressStatistics>,
    queue: LinkAudioConsumer,
    retired_rejections: u64,
    converter: Egress,
    rate: u32,
    age_budget_ns: u64,
    native: [f32; BLOCK],
    encoded: [u8; BLOCK * 2 + 64],
    pcm_used: usize,
    pcm_position: usize,
    encoder: Option<EncoderClock>,
    reset_encoder: bool,
    pending: Option<Pending>,
    conversion: Option<Conversion>,
    anchor: Option<Anchor>,
    clock: Option<Arc<SourceClock>>,
    station_owner: Option<Arc<GenerationWork>>,
    awaiting_successor: bool,
    private_reply: Option<rpt_advanced_core::link::PeerReply>,
    media_isolation: Option<Arc<rpt_advanced_core::link::MediaIsolation>>,
    isolation_epoch: u64,
    meters: Option<MeterWriters>,
    meter_time_ms: u64,
    next_audio_ms: u64,
    unkey_ns: Option<u64>,
    idle_timestamp: u32,
    last_private_end: Option<u32>,
    private_losses: u64,
    sent: bool,
}
fn source_ns(sample: u64) -> u128 {
    u128::from(sample) * 1_000_000_000 / 48_000
}
impl Outbound {
    pub(super) fn new(rate: u32, queue: LinkAudioConsumer) -> Result<Self, Error> {
        Ok(Self {
            statistics: Arc::new(EgressStatistics::new()),
            queue,
            retired_rejections: 0,
            converter: Egress::new(rate, BLOCK).map_err(|_| Error::Allocation)?,
            rate,
            age_budget_ns: AGE_NS,
            native: [0.0; BLOCK],
            encoded: [0; BLOCK * 2 + 64],
            pcm_used: 0,
            pcm_position: 0,
            encoder: None,
            reset_encoder: true,
            pending: None,
            conversion: None,
            anchor: None,
            clock: None,
            station_owner: None,
            awaiting_successor: false,
            private_reply: None,
            media_isolation: None,
            isolation_epoch: 0,
            meters: None,
            meter_time_ms: 0,
            next_audio_ms: 0,
            unkey_ns: None,
            idle_timestamp: 0,
            last_private_end: None,
            private_losses: 0,
            sent: false,
        })
    }
    pub(super) fn private(
        rate: u32,
        queue: LinkAudioConsumer,
        reply: rpt_advanced_core::link::PeerReply,
    ) -> Result<Self, Error> {
        let mut sender = Self::new(rate, queue)?;
        sender.private_reply = Some(reply);
        Ok(sender)
    }
    /// Arm meters only where the provider exposes source-authenticated prepared PCM.
    pub(super) fn status_meters(&mut self, prepared: bool) -> (Option<Reader>, Option<Reader>) {
        if !prepared {
            return (None, None);
        }
        let (mixed, mixed_reader) = Tap::new();
        let (codec, codec_reader) = Tap::at_rate(self.rate).unzip();
        self.meters = Some(MeterWriters { mixed, codec });
        (Some(mixed_reader), codec_reader)
    }

    /// Retain a very-low-rate extended PCM packet for its negotiated capture
    /// interval and two native handoff periods.
    #[cfg(target_os = "linux")]
    pub(super) fn set_wire_codec(&mut self, codec: Option<&str>) {
        let Some(rate) = codec
            .and_then(|codec| codec.strip_prefix("slin@"))
            .and_then(|rate| rate.parse::<u64>().ok())
            .filter(|&rate| rate > 0)
        else {
            return;
        };
        let cadence_ns = 1_000u64.div_ceil(rate) * 1_000_000;
        self.age_budget_ns = AGE_NS.max(cadence_ns + BLOCK_NS * 2);
    }

    /// Select the provenance of the next private segment before feeding the encoder.
    /// A prompt belongs to the call; station programme additionally belongs to its live RF stream.
    pub(super) fn private_stream(
        &mut self,
        clock: Option<&Arc<SourceClock>>,
        owner: Option<&Arc<GenerationWork>>,
    ) -> Result<(), Error> {
        let same_clock = match (self.clock.as_ref(), clock) {
            (Some(active), Some(next)) => Arc::ptr_eq(active, next),
            (None, None) => true,
            _ => false,
        };
        let same_station = match (self.station_owner.as_ref(), owner) {
            (Some(active), Some(next)) => Arc::ptr_eq(active, next),
            (None, None) => true,
            _ => false,
        };
        if !same_clock || !same_station {
            self.discard()?;
            if !same_clock {
                self.anchor = None;
            }
            self.clock = clock.cloned();
            self.station_owner = owner.cloned();
        }
        Ok(())
    }
    /// Leave the live station stream in place until its finite tail is sent.
    pub(super) fn private_idle(&self) -> bool {
        self.clock.is_none() || self.unkey_ns.is_none()
    }
    pub(super) fn ready_for_private_input(&mut self) -> bool {
        self.pending.is_none()
            && self.pcm_position == self.pcm_used
            && self.queue.peek_span().is_none()
    }
    pub(super) fn station_now_ns(&self) -> Option<u64> {
        self.clock.as_ref().map(|clock| clock.now_ns())
    }
    pub(super) fn bind_clock(&mut self, clock: Arc<SourceClock>) {
        self.clock = Some(clock);
    }
    pub(super) fn bind_media_isolation(
        &mut self,
        gate: Arc<rpt_advanced_core::link::MediaIsolation>,
    ) {
        self.media_isolation = Some(gate);
    }
    fn media_current(&self) -> bool {
        self.media_isolation
            .as_ref()
            .is_none_or(|gate| gate.epoch() == self.isolation_epoch)
    }
    pub(super) fn redirect(
        &mut self,
        queue: LinkAudioConsumer,
        owner: Option<Arc<GenerationWork>>,
    ) -> Result<(), Error> {
        self.retired_rejections = self
            .retired_rejections
            .saturating_add(self.queue.dropped_samples());
        // The old queue and any blocked packet always retire. Only the partial
        // conversion on this connection may await a contiguous successor.
        self.awaiting_successor = self
            .station_owner
            .as_ref()
            .zip(owner.as_ref())
            .is_some_and(|(old, next)| Arc::ptr_eq(old, next) && next.is_current())
            && self.media_isolation.is_some()
            && self.isolation_epoch & 1 == 0
            && self.media_current()
            && self.clock.is_some()
            && self.pending.is_none()
            && self.pcm_used == self.pcm_position
            && self
                .conversion
                .as_ref()
                .is_some_and(|c| !c.drained && self.current(c.span.stream))
            && !self.converter.finishing();
        self.queue = queue;
        self.station_owner = owner;
        if !self.awaiting_successor {
            self.discard()?;
        }
        Ok(())
    }
    pub(super) fn private_losses(&self) -> u64 {
        self.private_losses
    }

    /// Revoke one call-owned prompt, including the provider's unsent packet.
    pub(super) fn cancel_private_prompt(&mut self, io: &mut PeerIo) -> Result<(), Error> {
        if self.private_reply.is_none() || self.clock.is_some() {
            return Err(Error::Admission);
        }
        // The private session owns a single-span queue and this buffer fits it.
        let _ = self.queue.read_span(&mut self.native);
        self.discard()?;
        io.reset_encoder()?;
        self.reset_encoder = false;
        self.unkey_ns = None;
        self.sent = false;
        Ok(())
    }

    fn discard(&mut self) -> Result<(), Error> {
        if let Some(meters) = &mut self.meters {
            meters.mixed.invalidate(Quality::Unavailable);
            if let Some(codec) = &mut meters.codec {
                codec.invalidate(Quality::Unavailable);
            }
        }
        if self.private_reply.is_some()
            && (self.pending.is_some()
                || self.pcm_position < self.pcm_used
                || self.converter.remaining_frames() != 0
                || self
                    .encoder
                    .as_ref()
                    .is_some_and(|clock| clock.source_end < clock.input_frames))
        {
            self.private_losses = self.private_losses.saturating_add(1);
        }
        self.awaiting_successor = false;
        self.pending = None;
        self.conversion = None;
        self.pcm_used = 0;
        self.pcm_position = 0;
        // Once the provider is reset, another empty source cut leaves it clean.
        self.reset_encoder |= self.encoder.take().is_some();
        self.converter.reset().map_err(|_| Error::Translation)
    }
    fn current(&self, stream: u64) -> bool {
        self.media_current()
            && self
                .station_owner
                .as_ref()
                .is_none_or(|owner| owner.is_current())
            && self.private_reply.as_ref().is_none_or(|reply| {
                !reply.ended() && (self.clock.is_none() || reply.phone_media_allowed())
            })
            && self
                .clock
                .as_ref()
                .is_none_or(|clock| clock.stream() == stream)
    }
    /// Return an absolute source/expiry wake. Each call handles at most one media item.
    pub(super) fn step(&mut self, io: &mut PeerIo, now_ms: u64) -> Result<Option<u64>, Error> {
        self.meter_time_ms = now_ms;
        let epoch = self.media_isolation.as_ref().map_or(0, |gate| gate.epoch());
        if self.isolation_epoch != epoch {
            self.isolation_epoch = epoch;
            self.discard()?;
        }
        let now = if self.private_reply.is_some() {
            // The private clock is available only on a qualified prepared peer.
            io.private_now()?
        } else if io.prepared_media() {
            now_ms.saturating_mul(1_000_000)
        } else {
            self.pcm_step(io, now_ms)?;
            return Ok(Some(self.next_audio_ms.saturating_mul(1_000_000)));
        };
        self.step_prepared(io, now)
    }

    fn step_prepared(&mut self, io: &mut PeerIo, now: u64) -> Result<Option<u64>, Error> {
        self.statistics.rejected.store(
            self.retired_rejections
                .saturating_add(self.queue.dropped_samples()),
            Ordering::Relaxed,
        );
        let oldest = self
            .pending
            .as_ref()
            .map(|pending| pending.expires.saturating_sub(self.age_budget_ns))
            .or_else(|| self.encoder.as_ref().map(|encoder| encoder.born_ns))
            .or_else(|| self.queue.peek_span().and_then(|span| span.span.born_ns));
        if let Some(born) = oldest {
            self.statistics
                .queue_age
                .fetch_max(now.saturating_sub(born), Ordering::Relaxed);
        }
        if let Some(pending) = &self.pending {
            if now >= pending.expires || !self.current(pending.stream) {
                self.statistics.expired.fetch_add(
                    u64::from(pending.source_frames) * 48_000 / u64::from(self.rate),
                    Ordering::Relaxed,
                );
                self.discard()?;
            } else {
                self.send(io, now)?;
            }
        } else if self.pcm_position < self.pcm_used {
            self.prepare(io, now, false)?;
            self.send(io, now)?;
        } else if self.queue.peek_span().is_some_and(|next| {
            next.span.born_ns.is_none_or(|born| born <= now) || !self.current(next.span.stream)
        }) {
            let read = self
                .queue
                .read_span(&mut self.native)
                .expect("peeked source span");
            if read
                .span
                .born_ns
                .is_none_or(|born| now >= born.saturating_add(self.age_budget_ns))
                || read.isolation_epoch != self.isolation_epoch
                || !self.current(read.span.stream)
            {
                self.statistics
                    .expired
                    .fetch_add(read.frames as u64, Ordering::Relaxed);
                if self.private_reply.is_some() {
                    self.private_losses = self.private_losses.saturating_add(1);
                }
                self.discard()?;
            } else {
                self.encode(io, read.span, read.frames, now)?;
                self.awaiting_successor = false;
                self.send(io, now)?;
            }
        }
        if let Some(pending) = &self.pending {
            return Ok(Some(pending.expires));
        }
        if self.pcm_position < self.pcm_used {
            return Ok(Some(now));
        }
        let queued = self.queue.peek_span();
        let next = queued.map(|span| span.span.born_ns.unwrap_or(now));
        if next.is_some_and(|deadline| deadline <= now) {
            return Ok(next);
        }
        let idle = self.idle_deadline(queued.is_none());
        if let Some(deadline) = idle.filter(|deadline| now >= *deadline) {
            // A queued successor proves this burst is still live. Wait for its
            // original time without flushing the FIR into a false finite tail.
            if let Some((queued, next)) = queued.zip(next)
                && queued.isolation_epoch == self.isolation_epoch
                && self.current(queued.span.stream)
                && self.continues_at(queued.span, next)
            {
                return Ok(Some(next));
            }
            // A replacement queue with no timely successor cannot flush old audio.
            if self.awaiting_successor {
                self.discard()?;
            }
            if self
                .conversion
                .as_ref()
                .is_some_and(|conversion| !conversion.drained)
            {
                let (audio, finished) = self.converter.finish().map_err(|_| Error::Translation)?;
                let count = audio.len();
                self.conversion.as_mut().expect("converter origin").drained = finished;
                self.converted(io, count, now, None)?;
                self.send(io, now)?;
                if count != 0 || !finished {
                    return Ok(Some(now));
                }
            }
            if self
                .encoder
                .as_ref()
                .is_some_and(|encoder| !encoder.drained)
            {
                self.prepare(io, now, true)?;
                self.send(io, now)?;
                if self.pending.is_some()
                    || self
                        .encoder
                        .as_ref()
                        .is_some_and(|encoder| !encoder.drained)
                {
                    return Ok(Some(now));
                }
            }
            // An idle marker is uncommitted media too: keep its source timestamp
            // while waiting for writable, but never retain it indefinitely.
            let expires = deadline.saturating_add(self.age_budget_ns);
            if self.private_reply.is_none()
                && self.sent
                && now < expires
                && !io.send_prepared(&[], 0, self.idle_timestamp)?
            {
                return Ok(next.into_iter().chain(Some(expires)).min());
            }
            self.sent = false;
            self.unkey_ns = None;
            return Ok(next);
        }
        Ok(next.into_iter().chain(idle).min())
    }
    fn idle_deadline(&self, queue_empty: bool) -> Option<u64> {
        let deadline = self.unkey_ns?;
        // Empty alone cannot distinguish an ended station burst from scheduling
        // jitter. Wait one additional native handoff period before starting
        // finite drain, without extending any original provider deadline.
        if queue_empty
            && self.clock.is_some()
            && !self.converter.finishing()
            && let Some(conversion) = self.conversion.as_ref()
            && self.current(conversion.span.stream)
        {
            let oldest = self
                .encoder
                .as_ref()
                .filter(|encoder| encoder.source_end < encoder.input_frames)
                .map_or(conversion.born_ns, |encoder| {
                    encoder.born_ns.min(conversion.born_ns)
                });
            let grace = deadline.saturating_add(BLOCK_NS);
            // Retain a millisecond of age budget for the provider's clock conversion.
            if grace.saturating_add(1_000_000) < oldest.saturating_add(self.age_budget_ns) {
                return Some(grace);
            }
        }
        Some(deadline)
    }
    fn continues_at(&self, span: AudioSpan, now: u64) -> bool {
        self.conversion.as_ref().is_some_and(|previous| {
            !previous.drained
                && !self.converter.finishing()
                && previous.span.stream == span.stream
                // A fresh Echo destination numbers its first talk from one.
                // Within a graph every burst edge still breaks continuity.
                && if previous.span.generation == span.generation {
                    previous.span.burst == span.burst
                } else {
                    self.station_owner.as_ref().is_some_and(|owner| owner.is_current())
                        && ((self.private_reply.is_some() && previous.span.burst == span.burst)
                            || (self.awaiting_successor && span.burst == 1))
                }
                && previous.next == span.source_start
                && now < previous.born_ns.saturating_add(self.age_budget_ns)
        })
    }
    fn encode(
        &mut self,
        io: &mut PeerIo,
        span: AudioSpan,
        count: usize,
        now: u64,
    ) -> Result<(), Error> {
        if !self.continues_at(span, now) {
            self.discard()?;
            self.conversion = Some(Conversion {
                span,
                next: span.source_start,
                output_samples: 0,
                born_ns: span.born_ns.expect("validated birth"),
                drained: false,
            });
        }
        self.conversion.as_mut().expect("conversion origin").next =
            span.source_start.wrapping_add(count as u64);
        self.unkey_ns = Some(now.saturating_add(BLOCK_NS));
        // The private owner uses no station clock for prompts and rejects retired calls
        // before entering this converter. Neither its private PCM nor the codec copy is metered.
        if (self.private_reply.is_none() || self.clock.is_some())
            && let Some(meters) = &mut self.meters
        {
            meters.mixed.observe(
                Span {
                    graph_generation: span.generation,
                    source_generation: span.stream,
                    first_sample: span.source_start,
                    end_ms: self.meter_time_ms,
                },
                &self.native[..count],
            );
        }
        let count = self
            .converter
            .process(&self.native[..count])
            .map_err(|_| Error::Translation)?
            .len();
        self.converted(io, count, now, Some(span))
    }
    fn converted(
        &mut self,
        io: &mut PeerIo,
        count: usize,
        now: u64,
        input: Option<AudioSpan>,
    ) -> Result<(), Error> {
        let conversion = self.conversion.as_mut().expect("conversion origin");
        let span = conversion.span;
        // Output count, not input partitions, locates samples retained by the FIR.
        let origin = conversion.source_ns(self.rate);
        let born = conversion.born_ns;
        conversion.output_samples = conversion.output_samples.saturating_add(count as u64);
        let next_origin = conversion.source_ns(self.rate);
        // Retained FIR output keeps its prior birth. Only output reaching this
        // input span may adopt this span's new clock mapping.
        conversion.born_ns =
            if let Some(span) = input.filter(|span| next_origin >= source_ns(span.source_start)) {
                conversion.span.generation = span.generation;
                conversion.span.burst = span.burst;
                span.born_ns
                    .expect("validated birth")
                    .saturating_add((next_origin - source_ns(span.source_start)) as u64)
            } else {
                born.saturating_add((next_origin - origin) as u64)
            };
        if count == 0 {
            return Ok(());
        }
        self.pcm_used = count;
        self.pcm_position = 0;
        self.unkey_ns = Some(now.saturating_add(BLOCK_NS));
        if self.encoder.is_none() {
            self.encoder = Some(EncoderClock {
                graph_generation: span.generation,
                stream: span.stream,
                origin_ns: origin,
                born_ns: born,
                wire_frames: 0,
                source_end: 0,
                input_frames: 0,
                drained: false,
            });
        } else {
            let encoder = self.encoder.as_mut().expect("existing encoder origin");
            // Attribute this meter interval to the graph of its first filtered sample.
            encoder.graph_generation = span.generation;
            // Only unbuffered codec input may adopt a newer clock mapping.
            // `born` still names the FIR's first retained sample, not this call.
            if encoder.source_end == encoder.input_frames {
                encoder.born_ns = born;
            }
        }
        self.prepare(io, now, false)
    }
    fn prepare(&mut self, io: &mut PeerIo, now: u64, flush: bool) -> Result<(), Error> {
        if self.reset_encoder {
            io.reset_encoder()?;
            self.reset_encoder = false;
        }
        let encoder = self.encoder.as_ref().expect("prepared encoder origin");
        if now >= encoder.born_ns.saturating_add(self.age_budget_ns)
            || !self.current(encoder.stream)
        {
            self.statistics.expired.fetch_add(
                ((self.pcm_used - self.pcm_position) as u64
                    + encoder.input_frames.saturating_sub(encoder.source_end))
                    * 48_000
                    / u64::from(self.rate),
                Ordering::Relaxed,
            );
            return self.discard();
        }
        let result = io.prepare_audio(
            &self.converter.retained_output(self.pcm_used)[self.pcm_position..],
            &mut self.encoded,
            flush,
        )?;
        if result.status == 2
            || (result.consumed_frames == 0 && result.encoded_bytes == 0 && !flush)
        {
            return Err(Error::Translation);
        }
        if (self.private_reply.is_none() || self.clock.is_some())
            && let Some(codec) = self
                .meters
                .as_mut()
                .and_then(|meters| meters.codec.as_mut())
        {
            codec.observe(
                Span {
                    graph_generation: encoder.graph_generation,
                    source_generation: encoder.stream,
                    first_sample: encoder.input_frames,
                    end_ms: self.meter_time_ms,
                },
                &self.converter.retained_output(self.pcm_used)
                    [self.pcm_position..self.pcm_position + result.consumed_frames],
            );
        }
        self.pcm_position += result.consumed_frames;
        let encoder = self.encoder.as_mut().expect("encoder origin");
        encoder.input_frames = encoder
            .input_frames
            .saturating_add(result.consumed_frames as u64);
        if result.encoded_bytes == 0 {
            encoder.drained = flush && result.status == 0;
            return Ok(());
        }
        let origin = encoder.origin_ns
            + u128::from(encoder.wire_frames) * 1_000_000_000 / u128::from(self.rate);
        let born = encoder.born_ns;
        let expires = born.saturating_add(self.age_budget_ns);
        let stream = encoder.stream;
        encoder.wire_frames = encoder
            .wire_frames
            .saturating_add(u64::from(result.packet_frames));
        let source_end = result
            .source_start_frames
            .saturating_add(u64::from(result.source_frames));
        encoder.born_ns = encoder.born_ns.saturating_add(
            (u128::from(source_end.saturating_sub(encoder.source_end)) * 1_000_000_000
                / u128::from(self.rate)) as u64,
        );
        encoder.source_end = source_end;
        if self
            .anchor
            .as_ref()
            .is_none_or(|anchor| anchor.stream != stream)
        {
            let mut call_ms = io
                .elapsed_ms()
                .wrapping_sub((now.saturating_sub(born) / 1_000_000) as u32);
            // A freshly delivered station block may have been born before the
            // end of an already sent silent packet. Retain the real birth for
            // expiry and keep the shared private wire clock moving forward.
            if let Some(end) = self.last_private_end
                && (call_ms.wrapping_sub(end) as i32) < 0
            {
                call_ms = end;
            }
            self.anchor = Some(Anchor {
                stream,
                source_ns: origin,
                call_ms,
            });
        }
        let anchor = self.anchor.as_ref().expect("encoder timestamp anchor");
        let delta_ms = (origin as i128 - anchor.source_ns as i128).div_euclid(1_000_000);
        let timestamp = anchor.call_ms.wrapping_add(delta_ms as u32);
        let end_origin = encoder.origin_ns
            + u128::from(encoder.wire_frames) * 1_000_000_000 / u128::from(self.rate);
        let end_timestamp = anchor.call_ms.wrapping_add(
            (end_origin as i128 - anchor.source_ns as i128).div_euclid(1_000_000) as u32,
        );
        let deadline = if self.private_reply.is_some() {
            let Some(deadline) = io.private_deadline(expires)? else {
                self.private_losses = self.private_losses.saturating_add(1);
                return self.discard();
            };
            Some(deadline)
        } else {
            None
        };
        self.pending = Some(Pending {
            deadline,
            bytes: result.encoded_bytes,
            frames: result.packet_frames,
            source_frames: result.source_frames,
            timestamp,
            end_timestamp,
            expires,
            stream,
        });
        Ok(())
    }
    fn send(&mut self, io: &mut PeerIo, now: u64) -> Result<(), Error> {
        if let Some(pending) = &self.pending {
            if !self.current(pending.stream) {
                return self.discard();
            }
            let accepted = if let Some(deadline) = pending.deadline {
                use crate::services::phone_media::PrivateSend;
                if io.private_now()? >= pending.expires {
                    return self.discard();
                }
                match io.send_private(
                    &self.encoded[..pending.bytes],
                    pending.frames,
                    pending.timestamp,
                    deadline,
                )? {
                    PrivateSend::Accepted => true,
                    PrivateSend::WouldBlock => false,
                    PrivateSend::Expired => return self.discard(),
                }
            } else {
                io.send_prepared(
                    &self.encoded[..pending.bytes],
                    pending.frames,
                    pending.timestamp,
                )?
            };
            if accepted {
                let age = now.saturating_sub(pending.expires.saturating_sub(self.age_budget_ns));
                self.statistics.ages[(age / 1_000_000).min(200) as usize]
                    .fetch_add(1, Ordering::Relaxed);
                self.statistics.accepted.fetch_add(1, Ordering::Relaxed);
                self.idle_timestamp = pending.end_timestamp;
                if pending.deadline.is_some() {
                    self.last_private_end = Some(pending.end_timestamp);
                }
                let duration_ns = u64::from(pending.frames) * 1_000_000_000 / u64::from(self.rate);
                self.pending = None;
                self.sent = true;
                self.unkey_ns = Some(now.saturating_add(duration_ns));
            } else {
                self.statistics.blocked.fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(())
    }
    fn pcm_step(&mut self, io: &mut PeerIo, now_ms: u64) -> Result<(), Error> {
        if now_ms < self.next_audio_ms {
            return Ok(());
        }
        let real = BLOCK
            - self
                .queue
                .read_at_isolation_epoch(&mut self.native, self.isolation_epoch);
        if !self.media_current() {
            return self.discard();
        }
        self.next_audio_ms = if real == 0 || !self.sent {
            now_ms
        } else {
            self.next_audio_ms
        }
        .saturating_add(20);
        if real != 0 {
            let audio = self
                .converter
                .process(&self.native[..real])
                .map_err(|_| Error::Translation)?;
            if !audio.is_empty() {
                io.write(audio)?;
                self.sent = true;
            }
        } else if self.sent {
            let (tail, finished) = self.converter.finish().map_err(|_| Error::Translation)?;
            if !tail.is_empty() {
                io.write(tail)?;
            } else if finished {
                io.write(&[])?;
                self.sent = false;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::session::tests::peer_with_egress;
    use rpt_advanced_core::audio::LinkAudioQueue;
    #[cfg(target_os = "linux")]
    #[test]
    fn public_echo_redirect_discards_unrelated_or_revoked_pcm() {
        use crate::fixture::station::LOCAL;
        use crate::link::session::tests::source_peer;
        use rpt_advanced_core::link::MediaIsolation;

        #[derive(Clone, Copy, Debug)]
        enum Cut {
            OtherOwner,
            NoIsolation,
            Held,
            ChangedEpoch,
            NoClock,
            StaleClock,
            Blocked,
            Partial,
            LaterBurst,
            SampleGap,
            SameGraphNewBurst,
            NoSuccessor,
            Drained,
            Isolation,
            Reopen,
            Retired,
        }

        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut host = crate::host::tests::host();
        let mut other = crate::host::tests::host();
        let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
        let different = other.runtime.node(LOCAL).unwrap().command_work().unwrap();
        assert!(different.is_current() && !Arc::ptr_eq(&owner, &different));
        let queue = || LinkAudioQueue::new(BLOCK, 1).unwrap().into_endpoints();

        for cut in [
            Cut::OtherOwner,
            Cut::NoIsolation,
            Cut::Held,
            Cut::ChangedEpoch,
            Cut::NoClock,
            Cut::StaleClock,
            Cut::Blocked,
            Cut::Partial,
            Cut::LaterBurst,
            Cut::SampleGap,
            Cut::SameGraphNewBurst,
            Cut::NoSuccessor,
            Cut::Drained,
            Cut::Isolation,
            Cut::Reopen,
            Cut::Retired, // Stops the station, so run last.
        ] {
            let (mut io, provider) = source_peer();
            let split = matches!(cut, Cut::Blocked | Cut::Partial);
            provider.lock().unwrap().encode_unit = Some(if split { 40 } else { 640 });
            if matches!(cut, Cut::Blocked) {
                provider.lock().unwrap().prepared_result = 1;
            }
            let clock = Arc::new(SourceClock::default());
            clock.restart();
            let isolation = Arc::new(MediaIsolation::default());
            let (_, initial) = queue();
            let mut outbound = Outbound::new(io.rate(), initial).unwrap();
            if !matches!(cut, Cut::NoClock) {
                outbound.bind_clock(Arc::clone(&clock));
            }
            if !matches!(cut, Cut::NoIsolation) {
                outbound.bind_media_isolation(Arc::clone(&isolation));
            }
            let (mut input, first) = queue();
            outbound.redirect(first, Some(owner.clone())).unwrap();
            let original = AudioSpan {
                generation: 1,
                burst: 1,
                stream: clock.stream(),
                source_start: 0,
                born_ns: Some(1_000_000_000),
            };
            assert_eq!(input.write(original, &[0.75; BLOCK]), 0);
            outbound.step(&mut io, 1000).unwrap();
            if split {
                assert!(outbound.pcm_position < outbound.pcm_used);
                assert_eq!(outbound.pending.is_some(), matches!(cut, Cut::Blocked));
            } else {
                let encoder = outbound.encoder.as_ref().unwrap();
                assert!(encoder.input_frames > encoder.source_end);
                assert!(outbound.converter.remaining_frames() > 0);
                assert!(provider.lock().unwrap().prepared.is_empty());
            }
            let _held = if matches!(cut, Cut::Held) {
                let hold = isolation.hold().unwrap();
                outbound.step(&mut io, 1001).unwrap();
                Some(hold)
            } else {
                None
            };
            if matches!(cut, Cut::ChangedEpoch) {
                drop(isolation.hold().unwrap());
            }
            if matches!(cut, Cut::StaleClock) {
                clock.restart();
            }

            if matches!(cut, Cut::Drained) {
                for now in 1020..1180 {
                    outbound.step(&mut io, now).unwrap();
                    if outbound.conversion.as_ref().is_some_and(|c| c.drained)
                        && outbound.pending.is_none()
                        && outbound.pcm_position == outbound.pcm_used
                    {
                        break;
                    }
                }
                assert!(outbound.conversion.as_ref().unwrap().drained);
                assert!(outbound.pending.is_none());
                assert_eq!(outbound.pcm_position, outbound.pcm_used);
            }

            let (mut successor, replacement) = queue();
            let next_owner = match cut {
                Cut::OtherOwner => &different,
                _ => &owner,
            };
            outbound
                .redirect(replacement, Some(Arc::clone(next_owner)))
                .unwrap();
            if matches!(
                cut,
                Cut::NoIsolation
                    | Cut::Held
                    | Cut::ChangedEpoch
                    | Cut::NoClock
                    | Cut::StaleClock
                    | Cut::Blocked
                    | Cut::Partial
                    | Cut::Drained
            ) {
                assert!(!outbound.awaiting_successor, "{cut:?}");
                assert!(outbound.pending.is_none() && outbound.ready_for_private_input());
                assert!(outbound.conversion.is_none() && outbound.encoder.is_none());
                continue;
            }
            let mut next = AudioSpan {
                generation: 2,
                source_start: BLOCK as u64,
                born_ns: Some(1_020_000_000),
                ..original
            };
            match cut {
                Cut::SampleGap => next.source_start += 1,
                Cut::LaterBurst => next.burst += 1,
                Cut::SameGraphNewBurst => {
                    next.generation = original.generation;
                    next.burst += 1;
                }
                _ => {}
            }
            if !matches!(cut, Cut::NoSuccessor) {
                assert_eq!(successor.write(next, &[0.0; BLOCK]), 0);
            }
            // Revoke after publication, before the peer owner consumes the queue.
            match cut {
                Cut::Isolation => drop(isolation.hold().unwrap()),
                Cut::Reopen => clock.restart(),
                Cut::Retired => {
                    assert!(host.fixture_stop(100));
                    assert!(!owner.is_current());
                }
                _ => {}
            }
            for now in 1020..1200 {
                outbound.step(&mut io, now).unwrap();
            }
            let state = provider.lock().unwrap();
            match cut {
                Cut::OtherOwner | Cut::SampleGap | Cut::SameGraphNewBurst | Cut::LaterBurst => {
                    // A padded packet carries exactly one clean 20 ms silent block.
                    // This encoder returns one byte per real sample, excluding padding.
                    assert_eq!(state.prepared_frames, [640, 0], "{cut:?}");
                    assert_eq!(state.prepared[0].0, vec![0; 160], "{cut:?}");
                }
                _ => {
                    assert!(state.prepared.is_empty(), "{cut:?}");
                    assert!(outbound.conversion.is_none() && outbound.encoder.is_none());
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn private_phone_send_retries_backpressure_and_discards_provider_expiry() {
        use crate::link::session::tests::private_phone_peer_on;
        use rpt_advanced_core::link::{PeerSignals, PhoneSource};

        let (mut io, provider) = private_phone_peer_on("1000");
        let (account_generation, call_generation) = io.generations();
        let source = PhoneSource::new(
            io.phone_account().unwrap().clone(),
            account_generation,
            io.identity().call_id().unwrap(),
            call_generation,
            1,
        )
        .unwrap();
        let reply = PeerSignals::for_phone(source.clone()).reply_target();
        let (mut input, queue) = LinkAudioQueue::new(BLOCK, 1).unwrap().into_endpoints();
        let mut outbound = Outbound::private(io.rate(), queue, reply.clone()).unwrap();
        // The provider supplies the expiry receipt, independent of test scheduling.
        outbound.age_budget_ns = 10_000_000_000;
        let mut enqueue = |io: &mut PeerIo, source_start, sample| {
            let span = AudioSpan {
                generation: source.call_generation(),
                source_start,
                stream: source.ingress(),
                born_ns: Some(io.private_now().unwrap()),
                ..AudioSpan::default()
            };
            assert_eq!(input.write(span, &[sample; BLOCK]), 0);
        };

        provider.lock().unwrap().prepared_result = 1;
        enqueue(&mut io, 0, 0.25);
        let expiry = outbound.step(&mut io, 0).unwrap().unwrap();
        assert_eq!(outbound.step(&mut io, 0).unwrap(), Some(expiry));
        assert!(!outbound.ready_for_private_input());
        assert_eq!(outbound.statistics.snapshot().blocked, 2);
        assert_eq!(outbound.statistics.snapshot().accepted, 0);
        provider.lock().unwrap().prepared_result = 0;
        outbound.step(&mut io, 0).unwrap();
        assert!(outbound.ready_for_private_input());
        assert_eq!(outbound.statistics.snapshot().accepted, 1);
        {
            let state = provider.lock().unwrap();
            assert_eq!(state.prepared.len(), 3);
            assert!(!state.prepared[0].0.is_empty());
            assert_eq!(state.prepared[0], state.prepared[1]);
            assert_eq!(state.prepared[0], state.prepared[2]);
        }

        provider.lock().unwrap().prepared_result = 2;
        enqueue(&mut io, BLOCK as u64, 0.5);
        outbound.step(&mut io, 0).unwrap();
        outbound.step(&mut io, 0).unwrap();
        assert_eq!(outbound.private_losses(), 1);
        assert_eq!(outbound.statistics.snapshot().accepted, 1);
        assert_eq!(provider.lock().unwrap().prepared.len(), 4);

        provider.lock().unwrap().prepared_result = 0;
        enqueue(&mut io, 2 * BLOCK as u64, 0.75);
        outbound.step(&mut io, 0).unwrap();
        assert_eq!(outbound.statistics.snapshot().accepted, 2);
        let state = provider.lock().unwrap();
        assert_eq!(state.prepared.len(), 5);
        assert_ne!(state.prepared[3].0, state.prepared[4].0);
        drop(state);

        // The retry can start before its deadline and lose the remaining time before
        // the final provider write.
        outbound.age_budget_ns = 250_000_000;
        provider.lock().unwrap().prepared_result = 1;
        enqueue(&mut io, 3 * BLOCK as u64, 0.125);
        let expiry = outbound.step(&mut io, 0).unwrap().unwrap();
        let selected_at = io.private_now().unwrap();
        assert!(selected_at < expiry);
        assert!(outbound.current(outbound.pending.as_ref().unwrap().stream));
        std::thread::sleep(std::time::Duration::from_nanos(expiry - selected_at));
        assert!(io.private_now().unwrap() >= expiry);
        provider.lock().unwrap().prepared_result = 0;
        outbound.send(&mut io, selected_at).unwrap();
        assert!(outbound.ready_for_private_input());
        assert_eq!(outbound.private_losses(), 2);
        assert_eq!(outbound.statistics.snapshot().accepted, 2);
        assert_eq!(provider.lock().unwrap().prepared.len(), 6);

        outbound.age_budget_ns = 10_000_000_000;
        provider.lock().unwrap().prepared_result = 1;
        enqueue(&mut io, 4 * BLOCK as u64, 0.125);
        let _ = outbound.step(&mut io, 0).unwrap();
        let pending = outbound
            .pending
            .as_ref()
            .expect("the provider blocked this packet");
        assert!(pending.bytes > 0 && outbound.current(pending.stream));
        let acquired = io.private_now().unwrap();
        assert!(acquired < pending.expires);
        {
            let mut state = provider.lock().unwrap();
            assert_eq!(state.prepared.len(), 7);
            state.source_closed = true;
            state.prepared_result = 0;
        }
        // Place the normal provider hangup between selecting this packet and its final write.
        assert!(
            io.read_private(&mut |_| panic!("unexpected input during hangup"))
                .unwrap()
        );
        reply.retire();
        outbound.send(&mut io, acquired).unwrap();
        assert!(outbound.ready_for_private_input());
        assert_eq!(outbound.private_losses(), 3);
        assert_eq!(outbound.statistics.snapshot().accepted, 2);
        assert_eq!(provider.lock().unwrap().prepared.len(), 7);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn private_egress_drops_a_frame_that_has_no_provider_deadline() {
        use crate::link::session::tests::private_phone_peer_on;
        use rpt_advanced_core::link::{PeerSignals, PhoneSource};

        let (mut io, provider) = private_phone_peer_on("1000");
        let (account_generation, call_generation) = io.generations();
        let source = PhoneSource::new(
            io.phone_account().unwrap().clone(),
            account_generation,
            io.identity().call_id().unwrap(),
            call_generation,
            1,
        )
        .unwrap();
        let reply = PeerSignals::for_phone(source.clone()).reply_target();
        let (mut input, queue) = LinkAudioQueue::new(BLOCK, 1).unwrap().into_endpoints();
        let mut outbound = Outbound::private(io.rate(), queue, reply).unwrap();
        // Leave less than one provider clock tick between the host decision
        // and expiry. Neither early execution nor scheduling delay can extend it.
        outbound.age_budget_ns = 999_999;
        let born = io.private_now().unwrap();
        let span = AudioSpan {
            generation: source.call_generation(),
            stream: source.ingress(),
            born_ns: Some(born),
            ..AudioSpan::default()
        };
        assert_eq!(input.write(span, &[0.25; BLOCK]), 0);
        let idle = born + BLOCK_NS;
        assert_eq!(outbound.step_prepared(&mut io, born).unwrap(), Some(idle));
        assert!(outbound.ready_for_private_input());
        let losses = outbound.private_losses();
        assert!(losses > 0);
        assert_eq!(outbound.step_prepared(&mut io, idle).unwrap(), None);
        assert_eq!(outbound.private_losses(), losses);
        assert!(provider.lock().unwrap().prepared.is_empty());
    }

    #[test]
    fn cancelled_private_prompt_drops_queued_pcm_and_leaves_the_provider_reset() {
        use rpt_advanced_core::link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource};

        let (mut io, _) = peer_with_egress(8000, true, true);
        let mut bytes = [0; 160];
        let samples = [0.25; 160];
        assert_eq!(
            io.prepare_audio(&samples, &mut bytes, false)
                .unwrap()
                .source_start_frames,
            0
        );
        assert_eq!(
            io.prepare_audio(&samples, &mut bytes, false)
                .unwrap()
                .source_start_frames,
            160
        );

        let call = PhoneSource::new(
            PhoneAccountId::new("account").unwrap(),
            1,
            PhoneCallId::new([5; 16]).unwrap(),
            1,
            2,
        )
        .unwrap();
        let reply = PeerSignals::for_phone(call.clone()).reply_target();
        let (mut input, queue) = LinkAudioQueue::new(BLOCK, 1).unwrap().into_endpoints();
        let mut outbound = Outbound::private(8000, queue, reply).unwrap();
        let (_, public_queue) = LinkAudioQueue::new(BLOCK, 1).unwrap().into_endpoints();
        let mut public_outbound = Outbound::new(8000, public_queue).unwrap();
        assert!(matches!(
            public_outbound.cancel_private_prompt(&mut io),
            Err(Error::Admission)
        ));
        let stream = call.ingress();
        let span = AudioSpan {
            stream,
            born_ns: Some(0),
            ..AudioSpan::default()
        };
        assert_eq!(input.write(span, &[0.25; BLOCK]), 0);
        outbound.anchor = Some(Anchor {
            stream,
            source_ns: 0,
            call_ms: 100,
        });
        outbound.last_private_end = Some(120);
        outbound.unkey_ns = Some(BLOCK_NS);
        outbound.sent = true;

        outbound.cancel_private_prompt(&mut io).unwrap();
        assert!(outbound.queue.peek_span().is_none());
        assert!(outbound.unkey_ns.is_none() && !outbound.sent);
        outbound.discard().unwrap();
        assert!(
            !outbound.reset_encoder,
            "the next empty source cut must retain the confirmed reset"
        );
        assert_eq!(
            outbound
                .anchor
                .as_ref()
                .map(|anchor| (anchor.stream, anchor.call_ms)),
            Some((stream, 100))
        );
        assert_eq!(outbound.last_private_end, Some(120));
        assert_eq!(
            io.prepare_audio(&samples, &mut bytes, false)
                .unwrap()
                .source_start_frames,
            0
        );
    }

    #[test]
    fn outgoing_phone_claim_retires_blocked_and_queued_link_audio() {
        use crate::link::ring::{InboundPolicy, InboundRing};
        use rpt_advanced_core::{
            controller::{ControllerSettings, CourtesySettings, NodeController},
            link::{AudioPeer, LinkAudio, MediaIsolation, Mode, SourcePosition},
        };

        let isolation = Arc::new(MediaIsolation::default());
        let (_incoming_writer, incoming) =
            InboundRing::open_receiver(48_000, InboundPolicy::Peer).unwrap();
        let (writer, wire) = LinkAudioQueue::new(BLOCK * 2, 4).unwrap().into_endpoints();
        let peer = AudioPeer::new("2000", Mode::TRANSCEIVE, incoming, writer, BLOCK, 0).unwrap();
        let (audio, mut dispatcher) = LinkAudio::new(vec![peer], BLOCK).unwrap();
        let mut audio = audio.with_media_isolation(&mut dispatcher, Arc::clone(&isolation));
        let (mut node, _) = NodeController::new(
            ControllerSettings {
                full_duplex: true,
                ..ControllerSettings::default()
            },
            vec![],
            vec![],
            CourtesySettings::default(),
        )
        .unwrap();
        let mut mix = |block: usize, now_ms: u64, value: f32| {
            audio
                .process(
                    &mut node,
                    true,
                    &mut [value; BLOCK],
                    SourcePosition {
                        generation: 1,
                        sample: (block * BLOCK) as u64,
                        stream: 1,
                        born_ns: Some(now_ms * 1_000_000),
                    },
                )
                .unwrap();
            assert_eq!(dispatcher.dispatch(1), 1);
        };

        let (mut io, provider) = peer_with_egress(48_000, true, true);
        let mut outbound = Outbound::new(48_000, wire).unwrap();
        outbound.bind_media_isolation(Arc::clone(&isolation));
        let (mixed, codec) = outbound.status_meters(true);
        let (mut mixed, mut codec) = (mixed.unwrap(), codec.unwrap());
        provider.lock().unwrap().prepared_result = 1;
        mix(0, 1000, 0.25);
        assert_eq!(outbound.step(&mut io, 1000).unwrap(), Some(1_200_000_000));
        assert_eq!(outbound.statistics.snapshot().blocked, 1);

        mix(1, 1021, 0.5);
        let stream = outbound.pending.as_ref().unwrap().stream;
        assert!(outbound.current(stream));
        let private_call = isolation.hold().unwrap();
        provider.lock().unwrap().prepared_result = 0;
        // A call can acquire isolation after the sender selected a writable packet.
        outbound.send(&mut io, 1_020_000_000).unwrap();
        assert!(outbound.pending.is_none());
        assert_eq!(provider.lock().unwrap().prepared.len(), 1);
        assert_eq!(outbound.step(&mut io, 1020).unwrap(), Some(1_021_000_000));
        assert!(outbound.pending.is_none());
        assert_eq!(mixed.latest().unwrap().quality, Quality::Unavailable);
        assert_eq!(codec.latest().unwrap().quality, Quality::Unavailable);
        outbound.step(&mut io, 1021).unwrap();
        assert_eq!(
            outbound.statistics.snapshot().expired_native_samples,
            BLOCK as u64
        );

        mix(2, 1041, 0.625);
        outbound.step(&mut io, 1041).unwrap();
        assert_eq!(provider.lock().unwrap().prepared.len(), 1);
        assert_eq!(outbound.statistics.snapshot().accepted, 0);

        drop(private_call);
        mix(3, 1061, 0.75);
        outbound.step(&mut io, 1061).unwrap();
        assert_eq!(outbound.statistics.snapshot().accepted, 1);
        let provider = provider.lock().unwrap();
        assert_eq!(provider.prepared_frames, [BLOCK as u32, BLOCK as u32]);
        assert_eq!(provider.prepared[0].0, vec![25; BLOCK]);
        assert_eq!(provider.prepared[1].0, vec![75; BLOCK]);
    }

    #[test]
    fn future_contiguous_span_keeps_the_live_fir_history() {
        for next_burst in [1, 2] {
            let (mut io, _) = peer_with_egress(8000, true, true);
            let (mut input, queue) = LinkAudioQueue::new(BLOCK * 2, 2).unwrap().into_endpoints();
            let mut outbound = Outbound::new(8000, queue).unwrap();
            let first = AudioSpan {
                generation: 1,
                burst: 1,
                stream: 1,
                born_ns: Some(1_000_000_000),
                ..AudioSpan::default()
            };
            input.write(first, &[0.25; BLOCK]);
            outbound.step(&mut io, 1000).unwrap();

            let second = AudioSpan {
                burst: next_burst,
                source_start: BLOCK as u64,
                born_ns: Some(1_021_000_000),
                ..first
            };
            input.write(second, &[0.5; BLOCK]);

            let before = outbound.statistics.snapshot().accepted;
            let next = outbound.step(&mut io, 1020).unwrap();
            if next_burst == first.burst {
                assert_eq!(
                    next, second.born_ns,
                    "wait for the same burst's next original span"
                );
                assert_eq!(outbound.statistics.snapshot().accepted, before);
                outbound.step(&mut io, 1021).unwrap();
                let conversion = outbound.conversion.as_ref().unwrap();
                assert_eq!(conversion.span, first);
                assert_eq!(conversion.next, 2 * BLOCK as u64);
            } else {
                assert!(
                    outbound.conversion.as_ref().unwrap().drained,
                    "a later burst must not delay the previous burst's finite tail"
                );
            }
        }
    }

    #[test]
    fn attached_private_tail_waits_one_bounded_period_when_the_queue_is_empty() {
        use rpt_advanced_core::link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource};
        use std::time::Instant;

        let call = PhoneSource::new(
            PhoneAccountId::new("account").unwrap(),
            1,
            PhoneCallId::new([5; 16]).unwrap(),
            1,
            2,
        )
        .unwrap();
        let signals = PeerSignals::for_phone(call);
        assert!(signals.authenticate_phone());
        let clock = Arc::new(SourceClock::new(Instant::now()));
        clock.restart();
        let span = AudioSpan {
            stream: clock.stream(),
            born_ns: Some(1_000_000_000),
            ..AudioSpan::default()
        };

        let (mut io, _) = peer_with_egress(48000, true, true);
        let (_, queue) = LinkAudioQueue::new(BLOCK, 1).unwrap().into_endpoints();
        let mut outbound = Outbound::private(48000, queue, signals.reply_target()).unwrap();

        // Generated replies must keep their original finite-packet timing.
        outbound.unkey_ns = Some(1_020_000_000);
        outbound.conversion = Some(Conversion {
            span,
            next: BLOCK as u64,
            output_samples: BLOCK as u64,
            born_ns: 1_000_000_000,
            drained: false,
        });
        assert_eq!(outbound.idle_deadline(true), Some(1_020_000_000));
        assert_eq!(outbound.idle_deadline(false), Some(1_020_000_000));

        // A finite station burst whose final packet has been sent parks only
        // through the extra interval, then closes without a further wake.
        outbound.bind_clock(clock);
        assert!(matches!(
            outbound.cancel_private_prompt(&mut io),
            Err(Error::Admission)
        ));
        let at_idle = outbound.step_prepared(&mut io, 1_020_000_000).unwrap();
        assert_eq!(at_idle, Some(1_040_000_000));
        assert!(outbound.continues_at(
            AudioSpan {
                source_start: BLOCK as u64,
                ..span
            },
            1_021_000_000
        ));
        assert_eq!(outbound.idle_deadline(false), Some(1_020_000_000));
        assert_eq!(
            outbound.step_prepared(&mut io, 1_040_000_000).unwrap(),
            None
        );
        assert!(outbound.conversion.as_ref().unwrap().drained);

        // Never hold a nearly expired source through the extra interval.
        outbound.conversion.as_mut().unwrap().drained = false;
        outbound.converter.reset().unwrap();
        outbound.unkey_ns = Some(1_190_000_000);
        assert_eq!(outbound.idle_deadline(true), Some(1_190_000_000));

        outbound.unkey_ns = Some(1_020_000_000);
        outbound.clock.as_ref().unwrap().restart();
        assert_eq!(outbound.idle_deadline(true), Some(1_020_000_000));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn changing_station_with_the_same_private_clock_discards_only_unsent_audio() {
        use crate::fixture::station::LOCAL;
        use crate::link::session::tests::private_phone_peer_on;
        use rpt_advanced_core::link::{PeerSignals, PhoneSource};

        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut host = crate::host::tests::host();
        let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
        let (mut io, provider) = private_phone_peer_on("1000");
        let (account, call) = io.generations();
        let source = PhoneSource::new(
            io.phone_account().unwrap().clone(),
            account,
            io.identity().call_id().unwrap(),
            call,
            1,
        )
        .unwrap();
        let activity = PeerSignals::for_phone(source);
        assert!(activity.authenticate_phone());
        let clock = Arc::new(SourceClock::default());
        clock.restart();
        let (mut input, queue) = LinkAudioQueue::new(BLOCK, 1).unwrap().into_endpoints();
        let mut outbound = Outbound::private(io.rate(), queue, activity.reply_target()).unwrap();
        outbound.private_stream(Some(&clock), Some(&owner)).unwrap();
        provider.lock().unwrap().encode_unit = Some(40);
        let now = io.private_now().unwrap();
        let span = AudioSpan {
            generation: 1,
            burst: 1,
            stream: clock.stream(),
            born_ns: Some(now),
            ..AudioSpan::default()
        };
        assert_eq!(input.write(span, &[0.25; BLOCK]), 0);
        outbound.step_prepared(&mut io, now).unwrap();
        assert!(outbound.pending.is_none() && outbound.pcm_position < outbound.pcm_used);
        assert_eq!(provider.lock().unwrap().prepared.len(), 1);
        let anchor = outbound.anchor.as_ref().unwrap().call_ms;
        outbound.private_stream(Some(&clock), None).unwrap();
        assert!(outbound.ready_for_private_input());
        assert_eq!(outbound.private_losses(), 1);
        assert_eq!(outbound.anchor.as_ref().unwrap().call_ms, anchor);
        assert_eq!(provider.lock().unwrap().prepared.len(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unrelated_graph_refresh_preserves_attached_phone_source_time() {
        use crate::link::session::tests::private_phone_peer_on;
        use rpt_advanced_core::link::{PeerSignals, PhoneSource};

        use crate::fixture::station::LOCAL;
        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut host = crate::host::tests::host();
        let owner = host.runtime.node(LOCAL).unwrap().command_work().unwrap();
        let mut capture = |refresh: bool, revoke: bool, stop: bool| {
            let (mut io, provider) = private_phone_peer_on("1000");
            let (account, call) = io.generations();
            let source = PhoneSource::new(
                io.phone_account().unwrap().clone(),
                account,
                io.identity().call_id().unwrap(),
                call,
                1,
            )
            .unwrap();
            let activity = PeerSignals::for_reverse_phone(source);
            assert!(activity.authenticate_phone());
            let reply = activity.reply_target();
            assert!(reply.rx_muted() && reply.phone_media_allowed());
            let clock = Arc::new(SourceClock::new(std::time::Instant::now()));
            clock.restart();
            let (mut input, queue) = LinkAudioQueue::new(BLOCK, 1).unwrap().into_endpoints();
            let mut outbound = Outbound::private(io.rate(), queue, reply.clone()).unwrap();
            assert_eq!(io.rate(), 8000);
            provider.lock().unwrap().encode_unit = Some(160);

            // Same call, device, burst and successive 20 ms source positions.
            // Only the adapter generation changes when another route joins.
            let start = io.private_now().unwrap();
            for block in 0..6_u64 {
                let now = start + block * BLOCK_NS;
                let span = AudioSpan {
                    generation: if refresh && block >= 3 { 2 } else { 1 },
                    burst: 1,
                    source_start: block * BLOCK as u64,
                    stream: clock.stream(),
                    born_ns: Some(now),
                };
                outbound.private_stream(Some(&clock), Some(&owner)).unwrap();
                let level = (block + 1) as f32 / 10.;
                assert_eq!(input.write(span, &[level; BLOCK]), 0);
                if block == 3 {
                    assert!(!outbound.continues_at(
                        AudioSpan {
                            generation: 2,
                            burst: 2,
                            ..span
                        },
                        now
                    ));
                    // The converter and packetizer still owe exactly one unit.
                    let encoder = outbound.encoder.as_ref().unwrap();
                    let buffered = encoder.input_frames - encoder.source_end;
                    assert_eq!(
                        outbound.converter.remaining_frames() + u128::from(buffered),
                        160
                    );
                    assert_eq!(outbound.statistics.snapshot().accepted, 2);
                    if revoke {
                        // A real grant cut after enqueue must discard both pieces.
                        activity.set_reverse_phone_attachment(false);
                        assert!(!reply.phone_media_allowed());
                    }
                    if stop {
                        assert!(host.fixture_stop(100));
                        assert!(!owner.is_current());
                        assert!(reply.phone_media_allowed());
                    }
                }
                provider.lock().unwrap().call_elapsed = 200 + block as u32 * 20;
                for _ in 0..3 {
                    outbound.step_prepared(&mut io, now).unwrap();
                    if outbound.ready_for_private_input() {
                        break;
                    }
                }
                assert!(outbound.ready_for_private_input());
                if (revoke || stop) && block == 3 {
                    break;
                }
            }
            // Drive the ordinary finite tail without waiting on a wall-clock timer.
            for tick in 120..200_u64 {
                let now = start + tick * 1_000_000;
                if outbound.step_prepared(&mut io, now).unwrap().is_none() {
                    break;
                }
            }
            let stats = outbound.statistics.snapshot();
            assert_eq!((stats.blocked, stats.rejected_native_samples), (0, 0));
            if !revoke && !stop {
                assert_eq!(stats.expired_native_samples, 0);
            }
            let state = provider.lock().unwrap();
            assert!(state.prepared_frames.iter().all(|&n| n == 160));
            let first = state.prepared[0].1;
            let times = state
                .prepared
                .iter()
                .map(|(_, t)| t.wrapping_sub(first))
                .collect::<Vec<_>>();
            let levels = state
                .prepared
                .iter()
                .map(|(pcm, _)| pcm[80])
                .collect::<Vec<_>>();
            (times, levels, outbound.private_losses())
        };

        let (expected, markers, losses) = capture(false, false, false);
        assert_eq!(expected, [0, 20, 40, 60, 80, 100]);
        assert!(markers.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(losses, 0);
        let (retired, _, _) = capture(true, true, false);
        assert_eq!(retired, [0, 20]);
        let (actual, received, lost) = capture(true, false, false);
        assert_eq!(actual, expected, "private losses on refresh: {lost}");
        assert_eq!(received, markers);
        assert_eq!(lost, 0);
        let (revoked, _, _) = capture(true, false, true);
        assert_eq!(revoked, [0, 20]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn restarted_station_clock_drops_both_deferred_private_egress_spans() {
        use crate::link::session::tests::private_phone_peer_on;
        use rpt_advanced_core::link::{PeerSignals, PhoneSource};

        let (mut io, provider) = private_phone_peer_on("1000");
        let (account, call) = io.generations();
        let source = PhoneSource::new(
            io.phone_account().unwrap().clone(),
            account,
            io.identity().call_id().unwrap(),
            call,
            1,
        )
        .unwrap();
        let activity = PeerSignals::for_phone(source);
        assert!(activity.authenticate_phone());
        let clock = Arc::new(SourceClock::new(std::time::Instant::now()));
        clock.restart();
        let (mut input, queue) = LinkAudioQueue::new(3 * BLOCK, 3).unwrap().into_endpoints();
        let mut outbound = Outbound::private(io.rate(), queue, activity.reply_target()).unwrap();
        outbound.bind_clock(Arc::clone(&clock));
        // Test stream retirement independently of the real provider clock's expiry.
        outbound.age_budget_ns = 10_000_000_000;
        let now = io.private_now().unwrap().saturating_sub(5 * BLOCK_NS);
        let original = AudioSpan {
            generation: 1,
            burst: 1,
            stream: clock.stream(),
            born_ns: Some(now),
            ..Default::default()
        };
        assert_eq!(input.write(original, &[0.25; BLOCK]), 0);
        outbound.step_prepared(&mut io, now).unwrap();
        assert!(outbound.ready_for_private_input());
        assert_eq!(outbound.statistics.snapshot().accepted, 1);
        let idle = outbound.unkey_ns.unwrap();
        let sent_end = outbound.last_private_end.unwrap();

        // Successive station spans select the same clock without retiring the live tail.
        outbound.private_stream(Some(&clock), None).unwrap();
        assert_eq!(outbound.unkey_ns, Some(idle));
        assert_eq!(outbound.last_private_end, Some(sent_end));
        assert_eq!(outbound.anchor.as_ref().unwrap().stream, original.stream);
        assert!(!outbound.private_idle());

        for block in [1, 2] {
            let old = AudioSpan {
                source_start: (block * BLOCK) as u64,
                born_ns: Some(idle + block as u64 * BLOCK_NS),
                ..original
            };
            assert_eq!(input.write(old, &[0.5; BLOCK]), 0);
        }
        clock.restart();
        assert_eq!(
            outbound.step_prepared(&mut io, idle).unwrap(),
            Some(idle + 2 * BLOCK_NS)
        );
        assert_eq!(outbound.unkey_ns, None);
        assert_eq!(
            outbound.statistics.snapshot().expired_native_samples,
            BLOCK as u64
        );
        let losses = outbound.private_losses();
        assert!(losses > 0);

        assert_eq!(outbound.step_prepared(&mut io, idle).unwrap(), None);
        assert_eq!(
            outbound.statistics.snapshot().expired_native_samples,
            (2 * BLOCK) as u64
        );
        assert_eq!(outbound.private_losses(), losses + 1);
        assert_eq!(provider.lock().unwrap().prepared.len(), 1);

        let fresh = AudioSpan {
            source_start: (3 * BLOCK) as u64,
            stream: clock.stream(),
            born_ns: Some(idle + 3 * BLOCK_NS),
            ..original
        };
        assert_eq!(input.write(fresh, &[0.75; BLOCK]), 0);
        let resumed_at = idle + 3 * BLOCK_NS;
        let call_ms = ((resumed_at - now) / 1_000_000) as u32;
        assert!(call_ms > sent_end);
        provider.lock().unwrap().call_elapsed = call_ms;
        outbound.step_prepared(&mut io, resumed_at).unwrap();
        assert_eq!(outbound.statistics.snapshot().accepted, 2);
        let provider = provider.lock().unwrap();
        assert_eq!(provider.prepared.len(), 2);
        assert_eq!(provider.prepared[1].1, call_ms);
        assert!(provider.prepared[1].0.iter().any(|&sample| sample > 64));
    }

    #[test]
    fn pcm_playout_discards_a_queued_station_block_when_a_call_takes_the_route_and_unkeys_once() {
        use rpt_advanced_core::link::MediaIsolation;
        let (mut io, provider) = peer_with_egress(48_000, false, false);
        let (mut input, queue) = LinkAudioQueue::new(BLOCK * 2, 2).unwrap().into_endpoints();
        let isolation = Arc::new(MediaIsolation::default());
        let mut outbound = Outbound::new(48_000, queue).unwrap();
        outbound.bind_media_isolation(Arc::clone(&isolation));

        assert_eq!(input.write(AudioSpan::default(), &[0.25; BLOCK]), 0);
        outbound.step(&mut io, 0).unwrap();
        assert_eq!(provider.lock().unwrap().audio, [0.25; BLOCK]);

        let next = AudioSpan {
            source_start: BLOCK as u64,
            ..AudioSpan::default()
        };
        assert_eq!(input.write(next, &[0.75; BLOCK]), 0);
        // The PCM turn has selected the old epoch, but the call takes the route
        // before that block can be written to the peer.
        let call = isolation.hold().unwrap();
        outbound.pcm_step(&mut io, 20).unwrap();
        assert_eq!(provider.lock().unwrap().writes, [BLOCK]);
        assert!(outbound.queue.peek_span().is_none());

        outbound.step(&mut io, 20).unwrap();
        drop(call);
        outbound.step(&mut io, 40).unwrap();
        let provider = provider.lock().unwrap();
        assert_eq!(provider.writes, [BLOCK, 0]);
        assert_eq!(provider.audio, [0.25; BLOCK]);
    }

    #[test]
    fn finite_drain_can_need_more_than_one_bounded_converter_turn() {
        let (mut io, _state) = peer_with_egress(8000, true, true);
        let (mut input, output) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
        let mut outbound = Outbound::new(8000, output).unwrap();
        outbound.converter = Egress::new(8000, 1).unwrap();
        input.write(
            AudioSpan {
                born_ns: Some(0),
                ..AudioSpan::default()
            },
            &[0.25],
        );
        outbound.step(&mut io, 0).unwrap();
        assert_eq!(outbound.step(&mut io, 20).unwrap(), Some(BLOCK_NS));
        assert!(!outbound.conversion.as_ref().unwrap().drained);
        let successor = AudioSpan {
            source_start: 1,
            born_ns: Some(21_000_000),
            ..AudioSpan::default()
        };
        input.write(successor, &[0.5]);
        assert_eq!(outbound.step(&mut io, 20).unwrap(), Some(BLOCK_NS));
        outbound.step(&mut io, 21).unwrap();
        assert_eq!(outbound.conversion.as_ref().unwrap().span, successor);

        // A previously keyed PCM host can retain its idle marker across a
        // discontinuity while a new short source is still priming the FIR.
        let (mut io, _state) = peer_with_egress(8000, false, false);
        let (_, output) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
        let mut outbound = Outbound::new(8000, output).unwrap();
        outbound.converter = Egress::new(8000, 1).unwrap();
        assert!(outbound.converter.process(&[0.25]).unwrap().is_empty());
        outbound.sent = true;
        outbound.pcm_step(&mut io, 20).unwrap();
        assert!(outbound.sent, "unfinished drain must not publish unkey");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn very_slow_signed_linear_frames_extend_only_their_peer_age_budget() {
        for (codec, budget_ms) in [
            (None, 200),
            (Some("opus"), 200),
            (Some("slin@48000"), 200),
            (Some("slin@187"), 200),
            (Some("slin@5"), 240),
            (Some("slin@1"), 1040),
        ] {
            let (_, output) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
            let mut outbound = Outbound::new(8000, output).unwrap();
            outbound.set_wire_codec(codec);
            assert_eq!(outbound.age_budget_ns, budget_ms * 1_000_000, "{codec:?}");
        }
    }
}

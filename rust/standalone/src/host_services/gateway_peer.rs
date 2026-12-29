//! Product's serialized PCM peer adapter. Socket and pump remain off this owner.
use crate::{
    abi,
    iax::{gateway_outbound::Media, gateway_text},
};
use gateway_pcm::{
    Audio, Clock, Event, EventKind, Events, MAX_FRAMES as FRAMES, ScheduledSend, Sdk, Span,
};
use std::{ffi::c_void, num::NonZeroU64, ptr, sync::Arc};
use tokio::sync::oneshot;

const AGE: u64 = 200_000_000;
const COOKIE: usize = size_of::<u64>();

impl Handle {
    /// The worker keeps the receiver; a final Product drop cancels that exact lease.
    /// The transport supervisor drops its receiver on failure, fencing callbacks.
    pub(super) fn new(
        sdk: Sdk,
        media: Media,
        local: String,
        remote: String,
        stop: oneshot::Sender<()>,
    ) -> Option<Self> {
        if media.text.radio_enabled() && sdk.require_timed_pcm().is_err() {
            return None;
        }
        let frames = (media.rate / 50) as usize;
        if !(1..=FRAMES).contains(&frames) || stop.is_closed() || !media.audio.active(sdk.now_ns())
        {
            return None;
        }
        Some(Self {
            clock: Arc::new(Clock::new(sdk.clone())),
            local,
            remote,
            codec: media.codec,
            rate: media.rate,
            sdk,
            stop,
            origin: media.origin_ns,
            audio: media.audio,
            events: media.events,
            scheduled: media.scheduled,
            text: media.text,
            queued: None,
            recover_until: 0,
            last_radio_pcm: None,
            next: 0,
            event: None,
            frames,
            pcm: [0.; FRAMES],
            used: 0,
            prepared: false,
            reset: true,
            source: 0,
            cookie: 0,
            pending: None,
            digit_token: 0,
            pending_digit: None,
            sent: false,
            last: None,
        })
    }
}

#[derive(Clone, Copy)]
struct PcmSource {
    position: u64,
    expires: u64,
    original_rx_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RadioPcm {
    pub position: u64,
    pub frames: usize,
    pub expires: u64,
    pub original_rx_ns: u64,
}

impl RadioPcm {
    /// Validate on the current authenticated owner after negotiated authority.
    /// The ordered upper cursor rejects PCM from a not-yet-observed epoch.
    pub(super) fn allowed(
        self,
        ingress: gateway_text::RadioIngress,
        now: u64,
        release_cutoff: u64,
    ) -> bool {
        ingress.key_unkey_serial == Some(ingress.explicit_unkey_serial)
            && ingress
                .voice
                .is_some_and(|voice| voice.unkey_serial == ingress.explicit_unkey_serial)
            && release_cutoff < self.original_rx_ns
            && self.original_rx_ns <= now
            && now < self.expires
            && self.frames != 0
            && self
                .position
                .checked_add(self.frames as u64)
                .zip(ingress.tagged_through)
                .is_some_and(|(end, through)| end <= through)
    }
}

struct Queued {
    source: PcmSource,
    count: usize,
    pcm: [f32; FRAMES],
}
pub(super) struct Handle {
    pub clock: Arc<Clock>,
    pub local: String,
    pub remote: String,
    pub codec: String,
    pub rate: u32,
    sdk: Sdk,
    stop: oneshot::Sender<()>,
    origin: u64,
    audio: Audio,
    events: Events,
    scheduled: ScheduledSend,
    text: gateway_text::Peer,
    queued: Option<Queued>,
    recover_until: u64,
    last_radio_pcm: Option<RadioPcm>,
    next: u64,
    event: Option<(u64, Notice)>,
    frames: usize,
    pcm: [f32; FRAMES],
    used: usize,
    source: u64,
    cookie: u64,
    prepared: bool,
    sent: bool,
    reset: bool,
    last: Option<(u32, u64, u64)>,
    pending: Option<Pending>,
    digit_token: u64,
    pending_digit: Option<(u64, u64)>,
}

enum Notice {
    Digit(u8),
    Key(bool),
}

struct Pending {
    timestamp: u32,
    token: NonZeroU64,
    expires: u64,
    receipt: Option<bool>,
}

// Expand the provider's wrapping millisecond clock against the current
// monotonic position. A first source stamp may predate the call itself.
pub(super) fn birth(origin: u64, now: u64, timestamp: u32) -> u64 {
    let elapsed = now.saturating_sub(origin) / 1_000_000;
    let delta = timestamp.wrapping_sub(elapsed as u32) as i32;
    (origin + elapsed * 1_000_000).saturating_add_signed(i64::from(delta) * 1_000_000)
}

impl Handle {
    pub fn live(&self) -> bool {
        !self.stop.is_closed() && self.audio.active(self.sdk.now_ns())
    }

    pub fn elapsed(&self) -> u32 {
        (self.sdk.now_ns().saturating_sub(self.origin) / 1_000_000) as u32
    }

    // Read the common event stream. Never consume an input
    // event while its preceding observation is pending on the station.
    fn poll(&mut self, now: u64) -> std::io::Result<()> {
        if self
            .event
            .as_ref()
            .is_some_and(|(expiry, _)| *expiry <= now)
        {
            self.event = None;
        }
        for _ in 0..2 {
            if self.event.is_some() {
                break;
            }
            let Some(event) = self.events.receive(now)? else {
                break;
            };
            self.observe_event(event);
        }
        Ok(())
    }

    fn observe_event(&mut self, event: Event) {
        match event.kind {
            EventKind::Audio(ok) => {
                if let Some(pending) = self
                    .pending
                    .as_mut()
                    .filter(|p| (p.token.get(), p.expires) == (event.token, event.expires))
                {
                    pending.receipt = Some(ok);
                }
            }
            EventKind::Digit(digit) => self.event = Some((event.expires, Notice::Digit(digit))),
            EventKind::RemoteKey(on) => {
                self.recover_until = 0;
                self.event = Some((event.expires, Notice::Key(on)));
            }
            EventKind::DigitReceipt(_) => {
                if self.pending_digit == Some((event.token, event.expires)) {
                    self.pending_digit = None;
                }
            }
        }
    }

    pub(super) fn send_text(&self, text: &[u8]) -> i32 {
        if self.live() && self.text.send(self.sdk.now_ns(), text) {
            0
        } else {
            -1
        }
    }

    pub(super) fn send_digit(&mut self, digit: u8) -> i32 {
        let now = self.sdk.now_ns();
        if !matches!(digit, b'0'..=b'9' | b'A'..=b'D' | b'*' | b'#')
            || !self.live()
            || self.poll(now).is_err()
            || self.pending_digit.is_some_and(|(_, expiry)| now < expiry)
        {
            return -1;
        }
        let Some(token) = self.digit_token.checked_add(1) else {
            return -1;
        };
        let expires = now.saturating_add(AGE);
        let event = Event {
            kind: EventKind::Digit(digit),
            token,
            expires,
        };
        if !matches!(self.events.send(now, event), Ok(true)) {
            return -1;
        }
        self.digit_token = token;
        self.pending_digit = Some((token, expires));
        0
    }

    pub(super) fn radio_owner_snapshot(&self, out: &mut abi::rptadv_asl_radio_ingress_v1) -> i32 {
        let now = self.sdk.now_ns();
        if self.stop.is_closed() || !self.audio.active(now) {
            return abi::RPTADV_PEER_REMOTE_HANGUP;
        }
        let Some(ingress) = self.text.radio_ingress() else {
            return 0;
        };
        *out = abi::rptadv_asl_radio_ingress_v1 {
            struct_size: size_of::<abi::rptadv_asl_radio_ingress_v1>() as u32,
            abi_version: 1,
            now_ns: now,
            release_serial: ingress.explicit_unkey_serial,
            key_serial: ingress.key_unkey_serial.unwrap_or(u64::MAX),
            voice_serial: ingress.voice.map_or(u64::MAX, |voice| voice.unkey_serial),
            tagged_through: ingress.tagged_through.unwrap_or(0),
            pcm_position: 0,
            pcm_frames: 0,
            pcm_born_ns: 0,
            pcm_expires: 0,
        };
        if let Some(pcm) = self
            .last_radio_pcm()
            .filter(|pcm| pcm.allowed(ingress, now, 0))
        {
            out.pcm_position = pcm.position;
            out.pcm_frames = pcm.frames as u64;
            out.pcm_born_ns = pcm.original_rx_ns;
            out.pcm_expires = pcm.expires;
        }
        1
    }

    /// Metadata of the exact ordinary PCM callback just delivered on this owner.
    pub(super) fn last_radio_pcm(&self) -> Option<RadioPcm> {
        self.last_radio_pcm
    }

    pub unsafe fn read(
        &mut self,
        event: unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize),
        context: *mut c_void,
    ) -> i32 {
        self.last_radio_pcm = None;
        let now = self.sdk.now_ns();
        if self.stop.is_closed() || !self.audio.active(now) {
            return abi::RPTADV_PEER_REMOTE_HANGUP;
        }
        if self.poll(now).is_err() {
            return -1;
        }
        if let Some((_, signal)) = self.event.take() {
            match signal {
                Notice::Digit(digit) => unsafe {
                    event(context, 2, ptr::from_ref(&digit).cast(), 1)
                },
                Notice::Key(on) => unsafe {
                    event(context, if on { 4 } else { 5 }, ptr::null(), 0)
                },
            }
            return 0;
        }
        if let Some(text) = self.text.receive(now) {
            unsafe { event(context, 1, text.as_ptr().cast(), text.len()) };
            return 0;
        }
        if let Some(block) = self.queued.take() {
            if now >= block.source.expires {
                // Retrying the preceding gap already outlived the audio it
                // protected. Charging the elapsed interval again can keep
                // every following block waiting behind expired silence.
                self.recover_until = now.saturating_add(AGE);
            } else {
                return unsafe {
                    Self::read_block(
                        &mut self.next,
                        &mut self.queued,
                        &mut self.last_radio_pcm,
                        event,
                        context,
                        block.source,
                        &block.pcm[..block.count],
                    )
                };
            }
        }
        let received = if self.text.radio_enabled() {
            self.audio.receive_with_origin(now)
        } else {
            self.audio.receive(now)
        };
        match received {
            Ok(Some(block)) => unsafe {
                if now < self.recover_until {
                    // Keep the original source identity and reject overlaps.
                    self.next = self.next.max(block.position());
                    self.recover_until = 0;
                }
                Self::read_block(
                    &mut self.next,
                    &mut self.queued,
                    &mut self.last_radio_pcm,
                    event,
                    context,
                    PcmSource {
                        position: block.position(),
                        expires: block.expires(),
                        original_rx_ns: block.original_rx_ns(),
                    },
                    block.samples(),
                )
            },
            Ok(None) => 0,
            Err(_) => -1,
        }
    }

    unsafe fn read_block(
        next: &mut u64,
        queued: &mut Option<Queued>,
        last_radio_pcm: &mut Option<RadioPcm>,
        event: unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize),
        context: *mut c_void,
        source: PcmSource,
        pcm: &[f32],
    ) -> i32 {
        let position = source.position;
        if position > *next {
            let gap = (position - *next).min(u64::from(u32::MAX));
            *next += gap;
            let mut block = Queued {
                source,
                count: pcm.len(),
                pcm: [0.; FRAMES],
            };
            block.pcm[..pcm.len()].copy_from_slice(pcm);
            *queued = Some(block);
            unsafe { event(context, 6, ptr::null(), gap as usize) };
        } else {
            let skip = (*next - position).min(pcm.len() as u64) as usize;
            if let Some(samples) = pcm.get(skip..).filter(|samples| !samples.is_empty()) {
                *next = position.saturating_add(pcm.len() as u64);
                *last_radio_pcm = source.original_rx_ns.map(|original_rx_ns| RadioPcm {
                    position: position.saturating_add(skip as u64),
                    frames: samples.len(),
                    expires: source.expires,
                    original_rx_ns,
                });
                unsafe { event(context, 3, samples.as_ptr().cast(), samples.len()) };
            }
        }
        0
    }

    // Product retains one opaque cookie. This avoids turning 960 samples
    // into a byte string larger than its native 48 kHz S16 packet buffer.
    pub fn prepare(
        &mut self,
        pcm: &[f32],
        out: &mut [u8],
        flush: u32,
        result: &mut abi::rptadv_codec_encode_result_v1,
    ) -> i32 {
        if flush > 1 || self.prepared || self.pending.is_some() || !self.live() {
            return -1;
        }
        let take = pcm.len().min(self.frames - self.used);
        if !pcm[..take].iter().all(|s| s.is_finite()) {
            return -1;
        }
        *result = abi::rptadv_codec_encode_result_v1 {
            struct_size: size_of_val(result) as u32,
            status: 0,
            consumed_frames: 0,
            encoded_bytes: 0,
            packet_frames: 0,
            required_capacity: 0,
            source_start_frames: 0,
            source_frames: 0,
        };
        if out.len() < COOKIE {
            result.status = 2;
            result.required_capacity = COOKIE;
            return 2;
        }
        self.pcm[self.used..self.used + take].copy_from_slice(&pcm[..take]);
        self.used += take;
        result.consumed_frames = take;
        if self.used == self.frames || flush == 1 && self.used > 0 {
            self.pcm[self.used..self.frames].fill(0.);
            result.source_start_frames = self.source;
            result.source_frames = self.used as u32;
            result.packet_frames = self.frames as u32;
            result.encoded_bytes = COOKIE;
            self.source += self.used as u64;
            self.used = 0;
            self.cookie += 1;
            out[..COOKIE].copy_from_slice(&self.cookie.to_be_bytes());
            self.prepared = true;
        } else if flush == 0 {
            result.status = 1;
        }
        result.status as i32
    }

    pub fn reset(&mut self) -> i32 {
        self.prepared = false;
        self.pending = None;
        self.used = 0;
        self.source = 0;
        self.reset = true;
        0
    }

    pub fn send(&mut self, bytes: &[u8], frames: u32, timestamp: u32) -> Result<bool, ()> {
        let now = self.sdk.now_ns();
        if self.stop.is_closed() || !self.audio.active(now) {
            return Err(());
        }
        let end = bytes.is_empty();
        let valid = if end {
            frames == 0 && self.sent && !self.prepared
        } else {
            self.prepared && frames as usize == self.frames && bytes == self.cookie.to_be_bytes()
        };
        if !valid {
            return Err(());
        }
        self.poll(now).map_err(|_| ())?;
        if let Some(unit) = &self.pending {
            if unit.timestamp != timestamp {
                return Err(());
            }
            match unit.receipt {
                Some(true) => {
                    self.pending = None;
                    self.prepared = false;
                    self.sent = !end;
                    self.reset = end;
                    return Ok(true);
                }
                None if now < unit.expires => return Ok(false),
                _ => return Err(()),
            }
        }
        let birth = birth(self.origin, now, timestamp);
        let expires = birth.saturating_add(AGE);
        let position = self.last.map_or(0, |(previous, start, next)| {
            let delta = timestamp.wrapping_sub(previous) as i32;
            next.max(start.saturating_add_signed(i64::from(delta) * i64::from(self.rate) / 1000))
        });
        let samples = &self.pcm[..frames as usize];
        match self.scheduled.submit(
            now,
            Span {
                expires,
                position,
                timestamp_ms: timestamp,
                reset: self.reset,
                samples,
            },
        ) {
            Ok(Some(token)) => {
                self.last = Some((timestamp, position, position + u64::from(frames)));
                self.pending = Some(Pending {
                    timestamp,
                    token,
                    expires,
                    receipt: None,
                });
                Ok(false)
            }
            Ok(None) => Ok(false),
            Err(_) => Err(()),
        }
    }
}

#[cfg(test)]
#[path = "gateway_peer_tests.rs"]
mod tests;

#[cfg(test)]
mod timed_radio_pcm_tests {
    use super::*;

    #[test]
    fn gap_and_overlap_keep_original_receipt_only_for_the_delivered_pcm() {
        unsafe extern "C" fn event(ctx: *mut c_void, kind: u32, _: *const c_void, count: usize) {
            unsafe { ctx.cast::<(u32, usize)>().write((kind, count)) };
        }
        let mut next = 0;
        let mut queue = None;
        let mut metadata = None;
        let mut result = (0u32, 0usize);
        let context = ptr::from_mut(&mut result).cast();
        let source = PcmSource {
            position: 160,
            expires: 900,
            original_rx_ns: Some(25),
        };
        unsafe {
            Handle::read_block(
                &mut next,
                &mut queue,
                &mut metadata,
                event,
                context,
                source,
                &[0.25; 160],
            )
        };
        assert_eq!(result, (6, 160));
        assert!(metadata.is_none());
        let queued = queue.take().unwrap();
        next += 40;
        unsafe {
            Handle::read_block(
                &mut next,
                &mut queue,
                &mut metadata,
                event,
                context,
                queued.source,
                &queued.pcm[..queued.count],
            )
        };
        assert_eq!(result, (3, 120));
        assert_eq!(
            metadata,
            Some(RadioPcm {
                position: 200,
                frames: 120,
                expires: 900,
                original_rx_ns: 25
            })
        );
        // Repeated fully consumed PCM does not publish a second callback or receipt.
        result = (0, 0);
        metadata = None;
        assert_eq!(
            unsafe {
                Handle::read_block(
                    &mut next,
                    &mut queue,
                    &mut metadata,
                    event,
                    context,
                    source,
                    &[0.25; 160],
                )
            },
            0
        );
        assert_eq!(result, (0, 0));
        assert!(metadata.is_none());
        assert_eq!(next, 320);
    }

    #[test]
    fn tag_cannot_pass_new_release_cutoff_or_overtake_ordered_epoch_proof() {
        let proof = gateway_text::RadioIngress {
            explicit_unkey_serial: 1,
            key_unkey_serial: Some(1),
            tagged_through: Some(800),
            voice: Some(gateway_text::RadioVoice {
                position: 100,
                born_ns: 101,
                unkey_serial: 1,
            }),
        };
        let fresh = RadioPcm {
            position: 640,
            frames: 160,
            expires: 950,
            original_rx_ns: 101,
        };
        assert!(fresh.allowed(proof, 120, 100));
        assert!(!fresh.allowed(proof, 100, 100));
        assert!(!RadioPcm { frames: 0, ..fresh }.allowed(proof, 120, 100));
        assert!(!fresh.allowed(
            gateway_text::RadioIngress {
                voice: None,
                ..proof
            },
            120,
            100
        ));
        assert!(
            !RadioPcm {
                original_rx_ns: 100,
                ..fresh
            }
            .allowed(proof, 120, 100)
        );
        assert!(
            !RadioPcm {
                position: 800,
                ..fresh
            }
            .allowed(proof, 120, 100)
        );
        assert!(!fresh.allowed(
            gateway_text::RadioIngress {
                key_unkey_serial: None,
                ..proof
            },
            120,
            100
        ));
        assert!(!fresh.allowed(proof, 950, 100));
    }
}

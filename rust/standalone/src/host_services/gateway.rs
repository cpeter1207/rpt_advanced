//! Scheduled ASL ingress and egress on the Product serial owner. The gateway
//! owns the codec. Retain a complete source period locally until acceptance.
use super::{Asl, GatewayAdmission, PeerHandle, abi};
use crate::iax::{
    gateway::{Caller, Route, Scheduled, Signals},
    managed::Authority,
};
use rptadv_gateway_pcm::{Audio, Block, Clock, FRAMES, Kind, now_ns};
use std::{ffi::c_void, io::ErrorKind, ptr, sync::Arc};

const AGE: u64 = 200_000_000;
const COOKIE: usize = size_of::<u64>();

impl GatewayAdmission {
    /// Bind incoming calls to the standalone peer table. Select the scheduled
    /// profile explicitly before listening. Legacy queues cannot be adopted.
    ///
    /// # Safety
    ///
    /// The Product callbacks must refer to the host whose standalone peer
    /// table owns these wrappers. The lifetime contract of [Self::new] applies.
    pub unsafe fn standalone(table: *const abi::rptadv_asl_admission_v1) -> Option<Self> {
        // SAFETY: only the standalone host callbacks receive this PeerHandle.
        unsafe { Self::new(table, wrap) }
    }
}

pub(super) fn wrap(local: Authority, caller: &Caller, route: Route) -> Option<Box<PeerHandle>> {
    admitted(local, caller, route, None)
}
pub(super) fn admitted(
    local: Authority,
    caller: &Caller,
    route: Route,
    managed: Option<super::managed_asl::peers::Member>,
) -> Option<Box<PeerHandle>> {
    let scheduled = route.scheduled?;
    let signals = route.signals?;
    let frames = (route.rate / 50) as usize;
    if !(1..=FRAMES).contains(&frames) || !route.audio.active(now_ns()) {
        return None;
    }
    Some(Box::new(PeerHandle::Iax(Asl::Gateway(Box::new(Handle {
        local: local.wire.to_string(),
        remote: caller.remote.clone(),
        codec: route.codec,
        rate: route.rate,
        clock: Arc::default(),
        managed,
        audio: route.audio,
        signals,
        scheduled,
        queued: None,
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
        sent: false,
        last: None,
    })))))
}

pub(super) struct Handle {
    pub local: String,
    pub remote: String,
    pub codec: String,
    pub rate: u32,
    pub clock: Arc<Clock>,
    pub managed: Option<super::managed_asl::peers::Member>,
    audio: Audio,
    signals: Signals,
    scheduled: Scheduled,
    queued: Option<Block>,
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
}

enum Notice {
    Digit(u8),
    Key(bool),
}

struct Pending {
    timestamp: u32,
    token: u64,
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
        self.audio.active(now_ns())
    }

    pub fn elapsed(&self) -> u32 {
        (now_ns().saturating_sub(self.scheduled.origin) / 1_000_000) as u32
    }

    // Adapt the private phone event demultiplexer. Never consume an input
    // event while its preceding observation is pending on the station.
    fn poll(&mut self, now: u64) {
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
            let Some(event) = self.signals.next(now) else {
                break;
            };
            match event.kind {
                Kind::Audio(ok) => {
                    if let Some(pending) = self
                        .pending
                        .as_mut()
                        .filter(|p| (p.token, p.expires) == (event.token, event.expires))
                    {
                        pending.receipt = Some(ok);
                    }
                }
                Kind::Digit(digit) => self.event = Some((event.expires, Notice::Digit(digit))),
                Kind::Key(on) => self.event = Some((event.expires, Notice::Key(on))),
                Kind::DigitReceipt(_) => {}
            }
        }
    }

    pub unsafe fn read(
        &mut self,
        event: unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize),
        context: *mut c_void,
    ) -> i32 {
        let now = now_ns();
        if !self.audio.active(now) {
            return abi::RPTADV_PEER_REMOTE_HANGUP;
        }
        self.poll(now);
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
        let pending = self.queued.take().filter(|block| now < block.expires);
        if let Some(block) = pending.or_else(|| self.audio.receive(now)) {
            if block.position > self.next {
                let gap = (block.position - self.next).min(u64::from(u32::MAX));
                self.next += gap;
                self.queued = Some(block);
                unsafe { event(context, 6, ptr::null(), gap as usize) };
            } else {
                let samples = block.samples();
                self.next = block.position + samples.len() as u64;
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
        let now = now_ns();
        if !self.audio.active(now) {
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
        self.poll(now);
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
        let birth = birth(self.scheduled.origin, now, timestamp);
        let expires = birth.saturating_add(AGE).min(self.scheduled.expires);
        let position = self.last.map_or(0, |(previous, start, next)| {
            let delta = timestamp.wrapping_sub(previous) as i32;
            next.max(start.saturating_add_signed(i64::from(delta) * i64::from(self.rate) / 1000))
        });
        let samples = &self.pcm[..frames as usize];
        match self
            .scheduled
            .sender
            .submit(now, expires, position, timestamp, self.reset, samples)
        {
            Ok(token) => {
                self.last = Some((timestamp, position, position + u64::from(frames)));
                self.pending = Some(Pending {
                    timestamp,
                    token,
                    expires,
                    receipt: None,
                });
                Ok(false)
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(false),
            Err(_) => Err(()),
        }
    }
}

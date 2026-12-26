//! Phone proxy. Product still calls the same serial peer ABI. Its prepared
//! payload stays local, with the native encoder living exclusively in the gateway.
use super::{Error, PrivateCall, Transport, abi};
use crate::gateway_pcm::{
    Audio, Block, Clock, Event, Events, Kind, ScheduledReceiver, Worker, now_ns,
};
use crate::phone::{PreparedAccount, Protocol};
use std::{
    ffi::c_void,
    net::SocketAddr,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
};
const PACKET: usize = 160;
const AGE: u64 = 200_000_000;

/// A successful Product transfer requests an answer. Only the matching
/// worker receipt after the SIP ACK admits the endpoint to the media clock.
#[derive(Default)]
pub(crate) struct Admission {
    requested: AtomicBool,
    confirmed: AtomicBool,
}
impl Admission {
    pub(super) fn accept(&self) -> Result<(), Error> {
        self.requested
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| Error::Retired)
    }
    pub(crate) fn requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }
    pub(crate) fn confirm(&self) {
        self.confirmed.store(true, Ordering::Release);
    }
}

pub(super) struct Call {
    admission: Option<Arc<Admission>>,
    port: String,
    account: String,
    generation: u64,
    call: u64,
    remote: String,
    pub source: SocketAddr,
    pub digits: u32,
    start: u64,
    media: Mutex<Media>,
    clock: Arc<Clock>,
}

impl PrivateCall {
    pub(crate) fn gateway(
        row: &PreparedAccount,
        call: u64,
        source: SocketAddr,
        queue: Audio,
        worker: &mut Worker,
        digits: u32,
        admission: Option<Arc<Admission>>,
    ) -> std::io::Result<Self> {
        let generation = row.generation();
        Ok(Self(Transport::Gateway(Box::new(Call {
            admission,
            port: row.port_id().to_string(),
            account: row.account_id().to_string(),
            generation,
            call,
            remote: format!("{generation:016x}{call:016x}"),
            source,
            digits,
            // Product can anchor the first packet to a source born before the
            // transfer. Reserve its full age budget so that offset cannot wrap.
            start: now_ns().saturating_sub(AGE),
            media: Mutex::new(Media {
                queue,
                events: worker.events()?,
                scheduled: (row.protocol() == Protocol::Iax2)
                    .then(|| worker.scheduled_receiver())
                    .transpose()?,
                reset: false,
                last_source: 0,
                sent: None,
                dialed: None,
                symbol: None,
                sequence: 0,
                encoder: Encoder::default(),
                pending: None,
                next: 0,
            }),
            clock: Arc::new(Clock::new(crate::gateway_pcm::provider()?.clone())),
        }))))
    }
}

struct Media {
    queue: Audio,
    scheduled: Option<ScheduledReceiver>,
    reset: bool,
    last_source: u64,
    events: Events,
    sent: Option<InFlight<[u8; PACKET * 4]>>,
    dialed: Option<InFlight<u8>>,
    symbol: Option<Event>,
    sequence: u64,
    encoder: Encoder,
    pending: Option<Block>,
    next: u64,
}

// One retained request per operation, exactly as required by the private
// provider contract. Re-polling never emits a second packet.
struct InFlight<T> {
    data: T,
    token: u64,
    expires: u64,
    receipt: Option<bool>,
}
impl<T> InFlight<T> {
    fn observe(&mut self, ev: Event, accepted: bool) {
        if (ev.token, ev.expires) == (self.token, self.expires) {
            self.receipt = Some(accepted);
        }
    }
}
impl Media {
    fn poll(&mut self, now: u64) -> Result<(), Error> {
        if self.symbol.is_some_and(|e| now >= e.expires) {
            self.symbol = None;
        }
        for _ in 0..2 {
            if self.symbol.is_some() {
                break;
            }
            let Some(ev) = self.events.receive(now).map_err(|_| Error::Provider)? else {
                break;
            };
            match ev.kind {
                Kind::Audio(ok) => {
                    if let Some(unit) = &mut self.sent {
                        unit.observe(ev, ok);
                    }
                }
                Kind::DigitReceipt(ok) => {
                    if let Some(unit) = &mut self.dialed {
                        unit.observe(ev, ok);
                    }
                }
                Kind::Digit(_) => self.symbol = Some(ev),
                Kind::RemoteKey(_) => {}
            }
        }
        Ok(())
    }
}

struct Encoder {
    pcm: [f32; PACKET],
    used: usize,
    position: u64,
}
impl Default for Encoder {
    fn default() -> Self {
        Self {
            pcm: [0.; PACKET],
            used: 0,
            position: 0,
        }
    }
}

impl Call {
    pub fn permit(&self) -> Weak<Admission> {
        self.admission
            .as_ref()
            .map(Arc::downgrade)
            .unwrap_or_default()
    }
    fn pending(&self) -> bool {
        self.admission
            .as_ref()
            .is_some_and(|a| !a.confirmed.load(Ordering::Acquire))
    }
    pub fn established(&self) -> bool {
        !self.pending() && self.live()
    }
    pub fn identity(&self) -> (&str, &str, &str) {
        (&self.port, &self.account, &self.remote)
    }
    pub fn generations(&self) -> (u64, u64) {
        (self.generation, self.call)
    }
    fn media(&self) -> Result<MutexGuard<'_, Media>, Error> {
        self.media.try_lock().map_err(|_| Error::Provider)
    }
    pub fn live(&self) -> bool {
        self.media().is_ok_and(|m| m.queue.active(now_ns()))
    }
    pub fn elapsed(&self) -> u32 {
        (now_ns().saturating_sub(self.start) / 1_000_000) as u32
    }

    pub fn reset(&self) -> Result<(), Error> {
        let mut media = self.media()?;
        media.encoder = Encoder::default();
        media.sent = None;
        Ok(())
    }

    pub fn prepare(
        &self,
        pcm: &[f32],
        bytes: &mut [u8],
        flush: u32,
        out: &mut abi::rptadv_codec_encode_result_v1,
    ) -> Result<i32, Error> {
        if flush > 1 || bytes.is_empty() && pcm.is_empty() && flush == 0 {
            return Err(Error::Input);
        }
        let mut m = self.media()?;
        let e = &mut m.encoder;
        let take = pcm.len().min(PACKET - e.used);
        if !pcm[..take].iter().all(|sample| sample.is_finite()) {
            return Err(Error::Input);
        }
        *out = abi::rptadv_codec_encode_result_v1 {
            struct_size: size_of_val(out) as u32,
            status: 0,
            consumed_frames: 0,
            encoded_bytes: 0,
            packet_frames: 0,
            required_capacity: 0,
            source_start_frames: 0,
            source_frames: 0,
        };
        if bytes.len() < PACKET * 4 {
            out.status = 2;
            out.required_capacity = PACKET * 4;
            return Ok(2);
        }
        e.pcm[e.used..e.used + take].copy_from_slice(&pcm[..take]);
        e.used += take;
        out.consumed_frames = take;
        if e.used == PACKET || flush == 1 && e.used > 0 {
            e.pcm[e.used..].fill(0.);
            for (chunk, x) in bytes.chunks_exact_mut(4).zip(e.pcm) {
                chunk.copy_from_slice(&x.to_ne_bytes());
            }
            out.source_start_frames = e.position;
            out.source_frames = e.used as u32;
            out.packet_frames = PACKET as u32;
            out.encoded_bytes = PACKET * 4;
            e.position += e.used as u64;
            e.used = 0;
        } else if flush == 0 {
            out.status = 1
        }
        Ok(out.status as i32)
    }

    pub fn send(
        &self,
        bytes: &[u8],
        frames: u32,
        timestamp: u32,
        deadline: u32,
    ) -> Result<i32, Error> {
        if self.pending() {
            return Ok(1);
        }
        if frames != PACKET as u32 || bytes.len() != PACKET * 4 {
            return Err(Error::Input);
        }
        let expires = self.start + u64::from(deadline) * 1_000_000;
        let token = u64::from(timestamp) * 8;
        let mut media = self.media()?;
        let now = now_ns();
        media.poll(now)?;
        if let Some(sent) = &media.sent {
            if sent.token != token || sent.expires != expires || sent.data != bytes {
                return Err(Error::Input);
            }
            let result = match sent.receipt {
                Some(true) => 0,
                None if now < expires && media.queue.active(now) => return Ok(1),
                _ => 2,
            };
            media.sent = None;
            return Ok(result);
        }
        let pcm: [f32; PACKET] = std::array::from_fn(|i| {
            f32::from_ne_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap())
        });
        if media.queue.publish(now, token, expires, &pcm) {
            media.sent = Some(InFlight {
                data: bytes.try_into().unwrap(),
                token,
                expires,
                receipt: None,
            });
            Ok(1)
        } else {
            Ok(2)
        }
    }

    pub fn send_digit(&self, digit: u8) -> Result<i32, Error> {
        if self.pending() {
            return Ok(1);
        }
        if self.digits != 0 || !b"0123456789*#ABCD".contains(&digit) {
            return Err(Error::Input);
        }
        let mut media = self.media()?;
        let now = now_ns();
        media.poll(now)?;
        if let Some(sent) = &media.dialed {
            if sent.data != digit {
                return Err(Error::Input);
            }
            let result = match sent.receipt {
                Some(true) => 0,
                None if now < sent.expires && media.queue.active(now) => return Ok(1),
                _ => -1,
            };
            media.dialed = None;
            return Ok(result);
        }
        let token = media.sequence.checked_add(1).ok_or(Error::Retired)?;
        let expires = now + AGE;
        if !media
            .events
            .send(
                now,
                Event {
                    kind: Kind::Digit(digit),
                    token,
                    expires,
                },
            )
            .map_err(|_| Error::Provider)?
        {
            return Ok(-1);
        }
        media.sequence = token;
        media.dialed = Some(InFlight {
            data: digit,
            token,
            expires,
            receipt: None,
        });
        Ok(1)
    }

    /// The caller guarantees the advertised ABI extent and callback lifetime.
    pub unsafe fn read(
        &self,
        completion: u32,
        sink: *const abi::rptadv_peer_source_sink_v1,
        out: &mut abi::rptadv_peer_source_result_v1,
    ) -> Result<(), Error> {
        out.progress = 0;
        out.activity = 0;
        out.finish_pending = 0;
        out.represented_node_number = 0;
        let now = now_ns();
        let mut m = self.media()?;
        out.state = if m.queue.active(now) { 1 } else { 3 };
        if out.state == 3 || sink.is_null() {
            return Ok(());
        }
        if completion != 0
            || unsafe { std::ptr::addr_of!((*sink).struct_size).read_unaligned() }
                < size_of::<abi::rptadv_peer_source_sink_v1>() as u32
        {
            return Err(Error::Input);
        }
        let sink = unsafe { &*sink };
        if sink.abi_version != 1 || sink.host_clock_epoch == 0 {
            return Err(Error::Input);
        }
        m.poll(now)?;
        if let Some(Event {
            kind: Kind::Digit(symbol),
            ..
        }) = m.symbol
        {
            match unsafe { sink.digit.ok_or(Error::Input)?(sink.context, u32::from(symbol)) } {
                0 => {
                    m.symbol = None;
                    out.progress = 1;
                }
                1 => out.progress = 2,
                _ => return Err(Error::Input),
            }
            return Ok(());
        }
        if m.pending.as_ref().is_none_or(|b| now >= b.expires) {
            m.pending = if let Some(scheduled) = &mut m.scheduled {
                let Some((token, unit)) = scheduled.receive(now).map_err(|_| Error::Provider)?
                else {
                    return Ok(());
                };
                if unit.samples.is_empty() {
                    return Err(Error::Input);
                }
                // A span may expire before the receiver sees its reset flag.
                // Treat missing tokens as a discontinuity as well.
                let reset = unit.reset;
                let block = Block::copy(unit.position, unit.expires, unit.samples)
                    .map_err(|_| Error::Provider)?;
                m.reset |= reset || token.get() != m.last_source.saturating_add(1);
                m.last_source = token.get();
                Some(block)
            } else {
                m.queue
                    .receive(now)
                    .map_err(|_| Error::Provider)?
                    .map(|block| Block::copy(block.position(), block.expires(), block.samples()))
                    .transpose()
                    .map_err(|_| Error::Provider)?
            };
        }
        if m.reset {
            // Refusal retains both the discontinuity and its original span.
            match unsafe { sink.source_discontinuity.ok_or(Error::Input)?(sink.context) } {
                0 => m.reset = false,
                1 => {
                    out.progress = 2;
                    return Ok(());
                }
                _ => return Err(Error::Input),
            }
        }
        let Some(block) = m.pending.as_ref() else {
            return Ok(());
        };
        let start = m.next;
        let gap = start < block.position;
        let (count, taken) = if gap {
            let count = (block.position - start).min(u64::from(u32::MAX)) as u32;
            let taken = unsafe { sink.gap.ok_or(Error::Input)?(sink.context, start, count) };
            (count as usize, taken as usize)
        } else {
            let samples = &block.samples()[(start - block.position) as usize..];
            let birth = abi::rptadv_source_birth_v1 {
                struct_size: size_of::<abi::rptadv_source_birth_v1>() as u32,
                abi_version: 1,
                host_clock_epoch: sink.host_clock_epoch,
                born_ns: block.expires.saturating_sub(AGE),
            };
            let taken = unsafe {
                sink.audio_timed.ok_or(Error::Input)?(
                    sink.context,
                    start,
                    samples.as_ptr(),
                    samples.len(),
                    0,
                    &birth,
                )
            };
            (samples.len(), taken)
        };
        if taken > count {
            return Err(Error::Input);
        }
        m.next += taken as u64;
        if taken == count && !gap {
            m.pending = None;
        }
        out.progress = if taken == count { 1 } else { 2 };
        Ok(())
    }

    pub fn deadline(&self, after: u64) -> Result<(), Error> {
        self.clock.set_deadline(after);
        Ok(())
    }

    pub unsafe fn attach(
        &self,
        step: unsafe extern "C" fn(*mut c_void) -> i32,
        context: *mut c_void,
    ) -> Result<Registration, Error> {
        unsafe { self.clock.attach(step, context) }.map_err(|error| callback_error(error.kind()))
    }
}

fn callback_error(kind: std::io::ErrorKind) -> Error {
    match kind {
        std::io::ErrorKind::AlreadyExists => Error::Retired,
        _ => Error::Provider,
    }
}
pub(super) use crate::gateway_pcm::Registration;

#[cfg(test)]
#[test]
fn a_digit_receipt_must_match_both_the_pending_token_and_deadline() {
    let mut request = InFlight {
        data: b'5',
        token: 2,
        expires: 20,
        receipt: None,
    };
    let receipt = |token, expires, accepted| Event {
        kind: Kind::DigitReceipt(accepted),
        token,
        expires,
    };
    request.observe(receipt(1, 20, true), true);
    request.observe(receipt(2, 19, true), true);
    assert_eq!(request.receipt, None);
    request.observe(receipt(2, 20, false), false);
    assert_eq!(request.receipt, Some(false));
}

#[cfg(test)]
#[test]
fn only_a_duplicate_callback_maps_to_an_already_claimed_peer() {
    use std::io::ErrorKind;
    assert_eq!(callback_error(ErrorKind::AlreadyExists), Error::Retired);
    assert_eq!(callback_error(ErrorKind::WouldBlock), Error::Provider);
}

#[cfg(test)]
mod tests;

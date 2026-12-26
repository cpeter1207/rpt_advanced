//! Serial Product media owner for one station-authorized EchoLink QSO.
//! Only the asynchronous PCM task performs socket I/O.
use super::{Attachment, Binding, Call, Endpoint, Finish, Identity, pcm};
use crate::host_services::{abi, echo};
use rptadv_echo_ipc::exchange;
use std::{
    cell::UnsafeCell,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

const PACKET: usize = 640;

/// The control task revokes this grant before considering a replacement.
pub(super) struct Lease {
    pub key: Binding,
    pub id: Attachment,
    pub closed: AtomicBool,
    pub terminal: std::sync::OnceLock<echo::PeerObservation>,
    connected: AtomicBool,
    finish: AtomicU64,
    end: AtomicU64,
    disposition: AtomicU64,
}
impl Lease {
    #[cfg(test)]
    pub(super) fn revoked(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// A reused account or endpoint cannot report a different peer as connected.
    pub fn connection(&self, connected: Option<Attachment>) -> Result<(), ()> {
        if connected.is_some_and(|id| id != self.id) {
            return Err(());
        }
        self.connected.store(connected.is_some(), Ordering::Release);
        Ok(())
    }
    /// Echo the exact exclusive source end. A delayed disposition cannot
    /// acknowledge any other turn, attachment or incarnation.
    pub fn observe(&self, finish: Option<Finish>) -> Result<Option<(Finish, bool)>, ()> {
        let Some(record) = finish else {
            return Ok(None);
        };
        if record.attachment != self.id || record.token == 0 || record.token > u64::MAX / 4 {
            return Err(());
        }
        let previous = self.finish.load(Ordering::Acquire);
        let end = self.end.load(Ordering::Relaxed);
        let ack = self.disposition.load(Ordering::Acquire);
        if record.token == previous {
            if record.end != end || ack == record.token * 4 {
                return Err(());
            }
        } else {
            if record.token != previous + 1 || ack / 4 != previous || record.end < end {
                return Err(());
            }
            self.end.store(record.end, Ordering::Relaxed);
            self.finish.store(record.token, Ordering::Release);
        }
        Ok((ack / 4 == record.token).then_some((record, ack % 4 == 1)))
    }
    /// Preserve the confirmed sequence, clearing the pending disposition.
    pub fn confirm(&self, finish: Finish) {
        self.disposition.store(finish.token * 4, Ordering::Release);
    }
    pub fn revoke(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

pub(crate) struct Peer {
    pub identity: Identity,
    pub generation: u64,
    pub local: String,
    pub remote: String,
    pub clock: Arc<pcm::Clock>,
    sdk: pcm::Sdk,
    lease: Arc<Lease>,
    pub window: pcm::Lease,
    born: Instant,
    io: UnsafeCell<Serial>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.lease.revoke();
    }
}

impl Peer {
    pub(super) fn new(
        call: Call,
        endpoint: Endpoint,
    ) -> (
        Box<Self>,
        Arc<Lease>,
        tokio::task::AbortHandle,
        exchange::Writer<echo::PeerObservation>,
    ) {
        let Endpoint {
            attachment,
            grant: _,
            window,
            mut pump,
            sdk,
            audio,
            events,
            identity,
        } = endpoint;
        let lease = Arc::new(Lease {
            key: call.key,
            id: attachment,
            closed: false.into(),
            terminal: Default::default(),
            connected: false.into(),
            finish: 0.into(),
            end: 0.into(),
            disposition: 0.into(),
        });
        let marker = lease.clone();
        let pump_sdk = sdk.clone();
        let run = tokio::spawn(async move {
            let mut ticks = tokio::time::interval(std::time::Duration::from_millis(1));
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                if marker.closed.load(Ordering::Acquire) || pump.turn(pump_sdk.now_ns()).is_err() {
                    break;
                }
            }
            marker.revoke();
        })
        .abort_handle();
        let (publish, reports) = exchange::pair();
        let peer = Box::new(Self {
            generation: call.generation,
            local: call.key.port.to_string(),
            remote: identity.node.to_string(),
            identity,
            clock: Arc::new(pcm::Clock::new(sdk.clone())),
            sdk: sdk.clone(),
            lease: lease.clone(),
            born: Instant::now(),
            window,
            io: UnsafeCell::new(Serial {
                reports,
                sdk,
                audio,
                events,
                tx: Default::default(),
                rx: Default::default(),
            }),
        });
        (peer, lease, run, publish)
    }
    /// Check both authorities at handoff, even after a successful dial.
    pub(crate) fn selected(&self, station_current: impl FnOnce() -> bool) -> bool {
        self.state() == 1 && station_current()
    }
    pub(crate) fn current(&self) -> bool {
        !self.lease.closed.load(Ordering::Acquire) && self.sdk.now_ns() < self.window.expires()
    }

    /// Retain only an authority witness across a possibly reentrant registration.
    pub(crate) fn callback_current(&self) -> impl Fn() -> bool + 'static {
        let lease = Arc::clone(&self.lease);
        let sdk = self.sdk.clone();
        let window = self.window.clone();
        move || !lease.closed.load(Ordering::Acquire) && sdk.now_ns() < window.expires()
    }
    #[cfg(test)]
    pub(super) fn finished(&self) -> bool {
        let token = self.lease.finish.load(Ordering::Acquire);
        token > 0 && self.lease.disposition.load(Ordering::Acquire) == token * 4
    }
    pub(crate) fn state(&self) -> u32 {
        if !self.current() {
            return 3;
        }
        u32::from(self.lease.connected.load(Ordering::Acquire))
    }
    pub(crate) fn elapsed(&self) -> u32 {
        self.born.elapsed().as_millis() as u32
    }

    /// # Safety
    /// Only the registered serial owner may borrow queue state. No borrow is
    /// retained across a callback turn or registration teardown.
    pub(crate) unsafe fn serial(&self, apply: impl FnOnce(&mut Serial) -> i32) -> i32 {
        if !self.current() {
            return -1;
        }
        // SAFETY: the Product callback contract guarantees a single serial owner.
        let io = unsafe { &mut *self.io.get() };
        apply(io)
    }
    /// # Safety
    /// The calling Product serial owner provides readable spans for this turn.
    pub(crate) unsafe fn send_text(&self, sender: echo::ByteSpan, body: echo::ByteSpan) -> i32 {
        if !self.identity.text
            || self.state() != 1
            || sender.data.is_null()
            || body.data.is_null()
            || sender.length > 64
            || body.length > 4096
        {
            return -1;
        }
        let sender = unsafe { std::slice::from_raw_parts(sender.data, sender.length) };
        let body = unsafe { std::slice::from_raw_parts(body.data, body.length) };
        let expires = self
            .window
            .expires()
            .min(self.sdk.now_ns().saturating_add(exchange::TTL));
        let Some(text) = exchange::Text::copy(sender, body, expires) else {
            return -1;
        };
        unsafe { self.serial(|io| if io.reports.text.queue(text) { 0 } else { -1 }) }
    }
    /// # Safety
    /// Only the same registered serial owner may consume the observation ring.
    pub(crate) unsafe fn snapshot(&self) -> echo::PeerObservation {
        let mut record = self
            .lease
            .terminal
            .get()
            .copied()
            .or_else(|| unsafe { &mut *self.io.get() }.reports.latest())
            .unwrap_or_default();
        record.state = self.state();
        record
    }

    pub(crate) unsafe fn read(
        &self,
        completion: u32,
        sink: Option<&echo::PcmSink>,
        receive: impl FnOnce(&exchange::Text),
        out: &mut abi::rptadv_peer_source_result_v1,
    ) -> i32 {
        out.activity = 0;
        out.progress = 0;
        out.finish_pending = 0;
        out.represented_node_number = 0;
        out.state = self.state();
        if out.state == 3 {
            return 0;
        }
        // SAFETY: single Product serial turn borrows the offered sink synchronously.
        unsafe {
            self.serial(|io| {
                if completion != 0 {
                    let Some(token) = io.rx.waiting.take().filter(|_| completion <= 2) else {
                        return -1;
                    };
                    self.lease
                        .disposition
                        .store(token * 4 + u64::from(completion), Ordering::Release);
                    io.rx.last = token;
                    return 0;
                }
                let Some(sink) = sink else { return 0 };
                let now = self.sdk.now_ns();
                if let Some(text) = io.reports.text.next_current(now) {
                    receive(&text);
                    out.represented_node_number = text.represented;
                    out.progress = 1;
                    return 0;
                }
                match io.events.receive(now) {
                    Ok(Some(event)) => match event.kind {
                        pcm::EventKind::RemoteKey(on) => out.activity = if on { 1 } else { 2 },
                        pcm::EventKind::Audio(true) => io.tx.accepted = Some(event.token),
                        _ => return -1,
                    },
                    Ok(None) => {}
                    Err(_) => return -1,
                }
                io.rx.read(&mut io.audio, &self.lease, now, sink, out)
            })
        }
    }
}
pub(crate) struct Serial {
    sdk: pcm::Sdk,
    reports: exchange::Reader<echo::PeerObservation>,
    audio: pcm::Audio,
    events: pcm::Events,
    pub tx: Transmit,
    rx: Receive,
}
struct Receive {
    retained: Option<(u64, u64, usize)>,
    scratch: Box<[f32; pcm::MAX_FRAMES]>,
    position: u64,
    last: u64,
    waiting: Option<u64>,
    deadline: Option<u64>,
}
impl Default for Receive {
    fn default() -> Self {
        Self {
            retained: None,
            scratch: Box::new([0.; pcm::MAX_FRAMES]),
            position: 0,
            last: 0,
            waiting: None,
            deadline: None,
        }
    }
}
impl Receive {
    fn retain(&mut self, position: u64, expires: u64, samples: &[f32]) {
        self.scratch[..samples.len()].copy_from_slice(samples);
        self.retained = Some((position, expires, samples.len()));
    }

    unsafe fn read(
        &mut self,
        audio: &mut pcm::Audio,
        lease: &Lease,
        now: u64,
        sink: &echo::PcmSink,
        out: &mut abi::rptadv_peer_source_result_v1,
    ) -> i32 {
        let token = lease.finish.load(Ordering::Acquire);
        let finish = token > self.last;
        let end = lease.end.load(Ordering::Relaxed);
        if finish && self.position == end {
            self.waiting = Some(token);
            self.deadline = None;
            out.finish_pending = 1;
            return 0;
        }
        if self.retained.is_some_and(|(_, expires, _)| now >= expires) {
            self.retained = None;
        }
        if self.retained.is_none() {
            match audio.receive(now) {
                Ok(Some(block)) if now < block.expires() => {
                    let start = block.position();
                    let samples = block.samples();
                    if start <= self.position {
                        let skip = self.position - start;
                        if skip >= samples.len() as u64 {
                            return 0;
                        }
                        let data = &samples[skip as usize..];
                        let Some(write) = sink.audio else {
                            self.retain(start, block.expires(), samples);
                            return -1;
                        };
                        let n = unsafe {
                            write(sink.context, self.position, data.as_ptr(), data.len(), 0)
                        };
                        // A malformed consumer did not claim credit. Retain
                        // the already-popped block so it is not silently lost.
                        if n != data.len() {
                            self.retain(start, block.expires(), samples);
                        }
                        if n > data.len() {
                            return -1;
                        }
                        self.position += n as u64;
                        out.progress = if n == 0 { 2 } else { 1 };
                        return 0;
                    }
                    self.retain(start, block.expires(), samples);
                }
                Ok(_) => {}
                Err(_) => return -1,
            }
        }
        // The finite end can arrive before already scheduled PCM. Only fill
        // the final missing span once that PCM can no longer arrive on time.
        let next = if let Some((position, _, _)) = self.retained {
            position
        } else if finish && now >= *self.deadline.get_or_insert(now.saturating_add(250_000_000)) {
            end
        } else {
            return 0;
        };
        let n = if next > self.position {
            let count = (next - self.position).min(pcm::MAX_FRAMES as u64) as u32;
            let Some(gap) = sink.gap else { return -1 };
            let n = unsafe { gap(sink.context, self.position, count) };
            if n > count {
                return -1;
            }
            n as usize
        } else {
            let (Some((_, _, count)), Some(write)) = (self.retained, sink.audio) else {
                return -1;
            };
            let skip = (self.position - next) as usize;
            // A retained block is never advanced beyond its available credit.
            let data = &self.scratch[skip..count];
            let n = unsafe { write(sink.context, self.position, data.as_ptr(), data.len(), 0) };
            if n > data.len() {
                return -1;
            }
            if n == data.len() {
                self.retained = None;
            }
            n
        };
        self.position += n as u64;
        out.progress = if n == 0 { 2 } else { 1 };
        0
    }
}

/// The eight encoded bytes are an opaque reference to retained station PCM.
/// A full Product ring, expired block or late receipt cannot be reported as sent.
pub(crate) struct Transmit {
    samples: [f32; PACKET],
    used: usize,
    position: u64,
    origin: u64,
    pending: bool,
    sent: bool,
    accepted: Option<u64>,
}
impl Default for Transmit {
    fn default() -> Self {
        Self {
            samples: [0.; PACKET],
            used: 0,
            position: 0,
            origin: 0,
            pending: false,
            sent: false,
            accepted: None,
        }
    }
}
impl Transmit {
    pub(crate) fn reset(&mut self) -> i32 {
        self.position += if self.pending {
            PACKET as u64 + 1
        } else {
            u64::from(self.origin != 0)
        };
        self.origin = 0;
        self.pending = false;
        self.sent = false;
        self.used = 0;
        self.accepted = None;
        0
    }
    pub(crate) fn prepare(
        &mut self,
        data: &[f32],
        out: &mut [u8],
        flush: u32,
        result: &mut abi::rptadv_codec_encode_result_v1,
    ) -> i32 {
        if self.pending || flush > 1 || out.len() < 8 {
            return -1;
        }
        let consumed = data.len().min(PACKET - self.used);
        self.samples[self.used..self.used + consumed].copy_from_slice(&data[..consumed]);
        self.used += consumed;
        self.pending = self.used == PACKET || (flush != 0 && self.used != 0);
        let source = if self.pending { self.used } else { 0 };
        *result = abi::rptadv_codec_encode_result_v1 {
            struct_size: size_of_val(result) as u32,
            status: u32::from(!self.pending && flush == 0),
            consumed_frames: consumed,
            encoded_bytes: if self.pending { 8 } else { 0 },
            source_start_frames: self.origin,
            source_frames: source as u32,
            packet_frames: if self.pending { PACKET as u32 } else { 0 },
            required_capacity: 8,
        };
        if self.pending {
            self.samples[self.used..].fill(0.);
            out[..8].copy_from_slice(&self.position.to_le_bytes());
            self.origin += source as u64;
        }
        result.status as i32
    }
}
impl Serial {
    pub(crate) fn send(&mut self, data: &[u8], frames: u32, expires: u64) -> i32 {
        let tx = &mut self.tx;
        if data.is_empty() && frames == 0 {
            return 0;
        }
        if !tx.pending || frames != PACKET as u32 || data != tx.position.to_le_bytes() {
            return -1;
        }
        if !tx.sent {
            let now = self.sdk.now_ns();
            tx.sent = self.audio.publish(
                now,
                tx.position,
                expires.min(now.saturating_add(200_000_000)),
                &tx.samples,
            );
        }
        if tx.accepted.take() != Some(tx.position) {
            return 1;
        }
        tx.used = 0;
        tx.sent = false;
        tx.pending = false;
        tx.position += PACKET as u64;
        0
    }
}

#[cfg(test)]
#[path = "qso_tests.rs"]
mod tests;

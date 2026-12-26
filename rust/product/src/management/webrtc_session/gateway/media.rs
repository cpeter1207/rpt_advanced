//! Station side of one already admitted WebRTC graph attachment.

use super::{Fault, Grant, now_ns, run_pcm};
use crate::{
    host::webrtc::Endpoint,
    link::{
        ring::{FinishState, InboundObserver},
        session::status::ReceiveStatus,
        source_clock::SourceClock,
    },
};
use rpt_advanced_core::{audio::AudioSpan, link::RegenerationOrigin};
use rptadv_gateway_media_sdk::{
    Audio, Block, EventKind, Events, HardRelease, Lease, MAX_FRAMES as FRAMES, Pump as Worker,
    ScheduledSend, Span,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    net::UnixStream,
    task::JoinHandle,
    time::{MissedTickBehavior, interval},
};

const MAX_AGE: u64 = 200_000_000;
const TALK_WINDOW: u64 = 100_000_000;
const SILENT_LOSS: u64 = 1_000_000_000;

/// The control lane owns this handle. Dropping it retires only this endpoint.
pub(super) struct Pump {
    owner: Arc<Owner>,
    task: JoinHandle<()>,
}

struct Owner {
    ingress: InboundObserver,
    clock: Arc<SourceClock>,
    keys: Option<Arc<ReceiveStatus>>,
    lease: Lease,
    retired: AtomicBool,
    transport_drain_until: AtomicU64,
    confirming: AtomicBool,
    parent_eof: tokio::sync::Notify,
}

impl Owner {
    fn release(&self) {
        self.ingress.signals().revoke_webrtc_receive();
        if let Some(keys) = &self.keys {
            keys.observe(self.clock.now_ns() / 1_000_000, false);
        }
    }

    fn retire(&self) {
        // A graph redirect shares the session gate with its successor. The
        // abandoned task must not revoke the replacement after cancellation.
        if !self.retired.swap(true, Ordering::AcqRel) {
            self.ingress.signals().end();
            self.release();
        }
    }
}

impl Pump {
    #[cfg(test)]
    pub(super) fn start(
        endpoint: Endpoint,
        pair: (Worker, Audio),
        grant: &Grant,
        keys: Option<Arc<ReceiveStatus>>,
    ) -> Result<Self, Fault> {
        Self::start_inner(endpoint, pair, grant, keys, None)
    }

    /// Install only after both the graph receipt and the authenticated worker reply.
    pub(super) fn start_ordered(
        endpoint: Endpoint,
        pair: (Worker, Audio),
        grant: &Grant,
        keys: Option<Arc<ReceiveStatus>>,
        release: Option<UnixStream>,
    ) -> Result<Self, Fault> {
        if keys.is_some() != release.is_some() {
            return Err(Fault::Unavailable);
        }
        Self::start_inner(endpoint, pair, grant, keys, release)
    }

    fn start_inner(
        endpoint: Endpoint,
        pair: (Worker, Audio),
        grant: &Grant,
        keys: Option<Arc<ReceiveStatus>>,
        release: Option<UnixStream>,
    ) -> Result<Self, Fault> {
        let (mut path, mut worker) = Path::prepare(endpoint, pair, grant, keys)?;
        let owner = path.owner.clone();
        let gate = owner.clone();
        let mut transfer = Box::pin(async move {
            let transport_closed = path
                .run_ordered_with_pcm(release, run_pcm(&mut worker))
                .await
                == Ok(true);
            let requested = path.owner.transport_drain_until.load(Ordering::Acquire);
            let until = if requested != 0 {
                requested
            } else {
                path.owner.lease.expires()
            };
            if transport_closed && now_ns() < until && path.locally_admitted() {
                // Dropping the worker clears its shared lease. Preserve only the
                // original authorized deadline for the sealed local tail.
                path.owner
                    .transport_drain_until
                    .store(until, Ordering::Release);
                drop(worker);
                if path.seal_tail().is_ok() {
                    let mut pace = interval(Duration::from_millis(1));
                    pace.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    while now_ns() < until
                        && path.locally_admitted()
                        && path.poll_tail() == Ok(true)
                    {
                        pace.tick().await;
                    }
                }
            }
            path.owner.retire();
        });
        let task = tokio::spawn(std::future::poll_fn(move |cx| {
            if gate.retired.load(Ordering::Acquire) {
                // A parked fd is retained only until control acknowledges
                // its replacement. Cancellation drops both pinned owners.
                std::task::Poll::Pending
            } else {
                transfer.as_mut().poll(cx)
            }
        }));
        Ok(Self { owner, task })
    }

    /// Stop both directions before a graph exchange without closing the old
    /// descriptor, which the worker would treat as loss of the whole session.
    pub(super) fn park(&self) {
        self.owner.retire();
    }

    /// Fence this exact route upon a verified parent close. The stored
    /// authorization was already acknowledged before the parent disappeared.
    pub(super) fn seal_parent_eof(&self, until: u64) -> bool {
        if self.muted() || self.owner.ingress.signals().ended() || now_ns() >= until {
            return false;
        }
        if self.transport_draining() {
            return true;
        }
        self.owner
            .transport_drain_until
            .store(until, Ordering::Release);
        self.owner.parent_eof.notify_one();
        true
    }

    pub(super) fn active(&self) -> bool {
        !self.owner.ingress.signals().ended()
            && (self.transport_draining() || now_ns() < self.owner.lease.expires())
    }

    pub(super) fn transport_draining(&self) -> bool {
        !self.owner.ingress.signals().ended()
            && now_ns() < self.owner.transport_drain_until.load(Ordering::Acquire)
    }

    pub(super) fn muted(&self) -> bool {
        self.owner.keys.is_none() || self.owner.ingress.signals().receive_epoch() & 1 != 0
    }

    /// Compare the operational mute across polls without treating a normal
    /// end-of-talk or a privacy interval as a new operator action.
    pub(super) fn mute_epoch(&self) -> Option<RegenerationOrigin> {
        self.owner
            .ingress
            .signals()
            .reply_target()
            .regeneration_origin()
    }

    /// The worker must first acknowledge this exact grant extension.
    pub(super) fn renew(&self, next: &Grant) -> Result<(), Fault> {
        if !self.active()
            || self.owner.confirming.load(Ordering::Acquire)
            || self.owner.transport_drain_until.load(Ordering::Acquire) != 0
        {
            return Err(Fault::Unavailable);
        }
        self.owner
            .lease
            .renew(now_ns(), &next.pcm())
            .map_err(|_| Fault::Unavailable)
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.owner.retire();
        self.task.abort();
    }
}

fn transport_closed(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
    )
}

// Private test witness. This records only bounded scalar counts and emits
// one summary on retirement, never samples, coordinates, or peer identities.
#[derive(Debug, Default)]
struct FixtureWitness {
    transceive: bool,
    accepted_keys: u64,
    denied_keys: u64,
    key_off: u64,
    pcm_blocks: u64,
    unmatched_pcm: u64,
    denied_pcm: u64,
    accepted_frames: u64,
    confirmations: u64,
    downlink_frames: u64,
    local_epoch_changes: u64,
    active_key_expiries: u64,
}

impl Drop for FixtureWitness {
    fn drop(&mut self) {
        eprintln!("WEBRTC_STATION_IPC transceive={} {self:?}", self.transceive);
    }
}

/// Sole reader of station egress and sole producer of admitted browser audio.
struct Path {
    witness: Option<FixtureWitness>,
    endpoint: Endpoint,
    owner: Arc<Owner>,
    down: ScheduledSend,
    audio: Audio,
    events: Events,
    generation: u64,
    source: Option<(u64, AudioSpan)>,
    epoch: u64,
    permits: [u64; 2],
    blocked_through: u64,
    sample_until: u64,
    watchdog_until: u64,
    last_original_rx_ns: u64,
    released_after_ns: u64,
    release_serial: u64,
    finish_token: Option<u64>,
    release_key_floor: u64,
    release_pcm_floor: u64,
    retained: Option<(OwnedSpan, usize)>,
    next: Option<u64>,
    written: u64,
}

impl Path {
    fn prepare(
        endpoint: Endpoint,
        (mut worker, mut audio): (Worker, Audio),
        grant: &Grant,
        keys: Option<Arc<ReceiveStatus>>,
    ) -> Result<(Self, Worker), Fault> {
        if !endpoint.admitted() || grant.rate != 48_000 || !audio.active(now_ns()) {
            return Err(Fault::Unavailable);
        }
        let down = worker
            .open_scheduled_send()
            .map_err(|_| Fault::Unavailable)?;
        let events = worker.open_events().map_err(|_| Fault::Unavailable)?;
        let witness = std::env::var_os("RPTADV_TEST_WEBRTC_STATION_IPC")
            .filter(|value| value == "1")
            .map(|_| FixtureWitness {
                transceive: keys.is_some(),
                ..FixtureWitness::default()
            });
        let owner = Arc::new(Owner {
            ingress: endpoint.ingress.observer(),
            clock: endpoint.clock.clone(),
            keys,
            lease: worker
                .claim_lease(&mut audio)
                .map_err(|_| Fault::Unavailable)?,
            retired: AtomicBool::new(false),
            transport_drain_until: AtomicU64::new(0),
            confirming: AtomicBool::new(false),
            parent_eof: tokio::sync::Notify::new(),
        });
        Ok((
            Self {
                witness,
                epoch: endpoint.ingress.signals().receive_epoch(),
                endpoint,
                owner,
                down,
                audio,
                events,
                generation: grant.generation,
                source: None,
                permits: [0; 2],
                blocked_through: 0,
                sample_until: 0,
                watchdog_until: 0,
                last_original_rx_ns: 0,
                released_after_ns: 0,
                release_serial: 0,
                finish_token: None,
                release_key_floor: 0,
                release_pcm_floor: 0,
                retained: None,
                next: None,
                written: 0,
            },
            worker,
        ))
    }

    #[cfg(test)]
    async fn run_ordered(&mut self, release: Option<UnixStream>) -> Result<bool, ()> {
        self.run_ordered_with_pcm(release, std::future::pending())
            .await
    }

    async fn run_ordered_with_pcm(
        &mut self,
        mut release: Option<UnixStream>,
        pcm: impl std::future::Future<Output = std::io::Result<()>>,
    ) -> Result<bool, ()> {
        tokio::pin!(pcm);
        let mut confirm_until = None;
        let owner = self.owner.clone();
        let mut release_frame = [0; HardRelease::LEN];
        let mut release_read = 0;
        let mut pace = interval(Duration::from_millis(1));
        pace.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            if confirm_until.is_some_and(|until| now_ns() >= until || !self.locally_admitted()) {
                return Ok(false);
            }
            tokio::select! {
                biased;
                _ = owner.parent_eof.notified() => {
                    return Ok(release_read == 0 && confirm_until.is_none_or(|end| now_ns() < end));
                }
                bytes = async {
                    match &mut release {
                        Some(side) => side.read(&mut release_frame[release_read..]).await,
                        None => std::future::pending().await,
                    }
                } => {
                    #[cfg(test)]
                    if let Some(end) = confirm_until {
                        if CONFIRM_READ_PAUSE.with(|pause| pause.replace(false)) {
                            std::thread::sleep(Duration::from_nanos(end.saturating_sub(now_ns()) + 1_000_000));
                        }
                    }
                    if confirm_until.is_some_and(|end| now_ns() >= end) { return Ok(false); }
                    let bytes = match bytes {
                        Ok(0) if release_read == 0 => return Ok(true),
                        Ok(0) => return Err(()),
                        Ok(n) => n,
                        Err(error) if release_read == 0 && transport_closed(&error) => return Ok(true),
                        Err(_) => return Err(()),
                    };
                    release_read += bytes;
                    if release_read == release_frame.len() {
                        let record = HardRelease::decode(release_frame).ok_or(())?;
                        self.ordered_release(record)?;
                        if confirm_until.is_some() { return Ok(true); }
                        release_read = 0;
                    }
                    continue;
                }
                _ = &mut pcm, if confirm_until.is_none() => {
                    // The provider reports transport loss, queue failure and
                    // expiry alike. Stop all PCM intake and wait only for an
                    // independent release within the original talk budget.
                    let now = now_ns();
                    if release.is_none() || release_read != 0 || !self.locally_admitted()
                        || !self.audio.active(now) || !owner.ingress.signals().radio_keyed()
                    {
                        return Ok(false);
                    }
                    if self.finish_token.is_some() {
                        return Ok(true);
                    }
                    let until = self.watchdog_until.min(owner.lease.expires());
                    if now >= until {
                        return Ok(false);
                    }
                    owner.confirming.store(true, Ordering::Release);
                    confirm_until = Some(until);
                    continue;
                }
                _ = pace.tick() => {}
            }
            let now = now_ns();
            if !self.endpoint.admitted() || !self.audio.active(now) {
                return Ok(false);
            }
            if confirm_until.is_some() {
                continue;
            }
            if self.finish_token.is_some() {
                if !self.locally_admitted() {
                    self.release();
                }
                if self.poll_tail()? {
                    continue;
                }
            }
            self.send(now)?;
            if let Some(keys) = &owner.keys {
                self.receive(now, keys)?;
            }
        }
    }

    fn current(endpoint: &Endpoint, stream: u64, epoch: u64) -> bool {
        epoch & 1 == 0
            && endpoint.admitted()
            && stream == endpoint.clock.stream()
            && epoch == endpoint.isolation.epoch()
    }

    // Follow the native playout rules. Keep future spans queued, discard stale
    // or isolated ones, and never let a blocked worker stall station audio.
    fn send(&mut self, now: u64) -> Result<(), ()> {
        let endpoint = &mut self.endpoint;
        let local = endpoint.clock.now_ns();
        let mut pcm = [0.; FRAMES];
        for _ in 0..8 {
            let Some(next) = endpoint.egress.peek_span() else {
                break;
            };
            let epoch = next.isolation_epoch;
            if next.span.born_ns.is_some_and(|born| born > local)
                && Self::current(endpoint, next.span.stream, epoch)
            {
                break;
            }
            let read = endpoint.egress.read_span(&mut pcm).ok_or(())?;
            let span = read.span;
            let left = span.born_ns.map_or(0, |birth| {
                MAX_AGE.saturating_sub(local.saturating_sub(birth))
            });
            if left == 0 || !Self::current(endpoint, span.stream, epoch) {
                self.source = None;
                continue;
            }
            let position = span.source_start;
            // Time belongs to this span, not the identity of a contiguous native run.
            let source = AudioSpan {
                born_ns: None,
                ..span
            };
            let reset = self.source != Some((epoch, source));
            let expires = now.saturating_add(left).min(self.owner.lease.expires());
            match self.down.submit(
                now,
                Span {
                    expires,
                    position,
                    timestamp_ms: (position / 48) as u32,
                    reset,
                    samples: &pcm[..read.frames],
                },
            ) {
                Ok(Some(_)) => {
                    if let Some(witness) = &mut self.witness {
                        witness.downlink_frames =
                            witness.downlink_frames.saturating_add(read.frames as u64);
                    }
                    self.source = Some((
                        epoch,
                        AudioSpan {
                            source_start: position + read.frames as u64,
                            ..source
                        },
                    ))
                }
                Ok(None) => {
                    self.source = None;
                    break;
                }
                Err(_) => return Err(()),
            }
        }
        Ok(())
    }

    fn clear_pcm(&mut self) {
        self.retained = None;
        self.next = None;
        self.permits = [0; 2];
        self.sample_until = 0;
    }

    fn release(&mut self) {
        self.clear_pcm();
        self.watchdog_until = 0;
        self.released_after_ns = now_ns();
        self.owner.release();
        self.epoch = self.endpoint.ingress.signals().receive_epoch();
    }

    fn locally_admitted(&self) -> bool {
        let signals = self.endpoint.ingress.signals();
        let admitted = self.endpoint.admitted();
        #[cfg(test)]
        if admitted {
            LOCAL_ADMISSION_TEST_WAIT.with(|wait| {
                if let Some((started, finished)) = wait.borrow_mut().take() {
                    started.wait();
                    finished.wait();
                }
            });
        }
        admitted && !signals.ended() && self.epoch & 1 == 0 && signals.receive_epoch() == self.epoch
    }

    fn seal_tail(&mut self) -> Result<(), ()> {
        if self.finish_token.is_some() {
            return Ok(());
        }
        if !self.locally_admitted() || !self.endpoint.ingress.signals().radio_keyed() {
            self.release();
            return Ok(());
        }
        self.clear_pcm();
        self.watchdog_until = 0;
        self.finish_token = Some(self.endpoint.ingress.finish().map_err(|_| ())?);
        Ok(())
    }

    fn poll_tail(&mut self) -> Result<bool, ()> {
        let Some(token) = self.finish_token else {
            return Ok(false);
        };
        match self.endpoint.ingress.finish_status(token).map_err(|_| ())? {
            FinishState::Pending => Ok(true),
            FinishState::Drained | FinishState::Cancelled => {
                self.finish_token = None;
                let cutoff = self.released_after_ns;
                self.release();
                self.released_after_ns = cutoff;
                Ok(false)
            }
            FinishState::Failed => Err(()),
        }
    }

    fn ordered_release(&mut self, release: HardRelease) -> Result<(), ()> {
        if release.serial <= self.release_serial
            || release.key_floor < self.release_key_floor
            || release.pcm_floor < self.release_pcm_floor
        {
            return Err(());
        }
        self.release_serial = release.serial;
        self.release_key_floor = release.key_floor;
        self.release_pcm_floor = release.pcm_floor;
        // The authenticated floors already identify the old burst. Do not stamp
        // station arrival here or reject fresh rearm that was in transit.
        self.seal_tail()
    }

    fn receive(&mut self, now: u64, keys: &ReceiveStatus) -> Result<(), ()> {
        let epoch = self.endpoint.ingress.signals().receive_epoch();
        if epoch != self.epoch {
            if let Some(witness) = &mut self.witness {
                witness.local_epoch_changes += 1;
            }
            // Every earlier worker grant must have expired before queued data
            // can become eligible after a local mute or privacy transition.
            self.blocked_through = now.saturating_add(TALK_WINDOW);
            self.release();
        }
        if self.watchdog_until != 0 && now >= self.watchdog_until {
            if let Some(witness) = &mut self.witness {
                witness.active_key_expiries += 1;
            }
            self.released_after_ns = now;
            self.seal_tail()?;
            return Ok(());
        } else if self.sample_until != 0 && now >= self.sample_until {
            self.clear_pcm();
            // Expire only transport admission. Already admitted FIFO samples
            // still belong to this talk until a hard receive/graph fence.
            self.endpoint.ingress.signals().expire_webrtc_pcm();
        }
        // The worker emits one Key(true) carrying each accepted block's exact
        // deadline. A key alone cannot renew the station or publish audio.
        while let Some(event) = self.events.receive(now).map_err(|_| ())? {
            match event.kind {
                EventKind::RemoteKey(_) if event.token <= self.release_key_floor => continue,
                EventKind::RemoteKey(true)
                    if event.expires > self.blocked_through
                        && event.expires <= now.saturating_add(TALK_WINDOW) =>
                {
                    if let Some(witness) = &mut self.witness {
                        witness.accepted_keys += 1;
                    }
                    self.permits = [self.permits[1], event.expires];
                }
                kind => {
                    if let Some(witness) = &mut self.witness {
                        if kind == EventKind::RemoteKey(false) {
                            witness.key_off += 1;
                        } else {
                            witness.denied_keys += 1;
                        }
                    }
                    self.release();
                }
            }
        }
        for _ in 0..2 {
            // Consume the matching key exactly once, even when consecutive
            // packets share the same talk deadline. Only a retained prefix
            // already has a permit.
            let received = match self.retained.take() {
                Some(retained) => Some(retained),
                None => match self.audio.receive_with_origin(now).map_err(|_| ())? {
                    Some(block) if block.position() < self.release_pcm_floor => continue,
                    Some(block) => {
                        let permit = self
                            .permits
                            .iter_mut()
                            .find(|until| **until == block.expires());
                        if let Some(witness) = &mut self.witness {
                            witness.pcm_blocks += 1;
                            witness.unmatched_pcm += u64::from(permit.is_none());
                        }
                        permit.map(|permit| {
                            *permit = 0;
                            (OwnedSpan::copy(block), 0)
                        })
                    }
                    None => None,
                },
            };
            let Some((block, skip)) = received else { break };
            if !self.allowed(block.expires) || !self.accepts_origin(now, block.original_rx_ns) {
                if let Some(witness) = &mut self.witness {
                    witness.denied_pcm += 1;
                }
                continue;
            }
            let gap = self
                .next
                .map_or(0, |next| block.position.saturating_sub(next));
            if gap != 0 {
                if gap >= 9_600 {
                    self.release();
                    continue;
                }
                let accepted = self.endpoint.ingress.gap(gap).map_err(|_| ())?;
                self.written += accepted;
                self.next = Some(block.position - (gap - accepted));
                if accepted < gap {
                    self.retained = Some((block, skip));
                    break;
                }
            }
            let deadline = block.expires;
            let original_rx_ns = block.original_rx_ns;
            let accepted = self.write(&block.samples()[skip..], deadline)?;
            self.written += accepted as u64;
            self.next = Some(block.position + (skip + accepted) as u64);
            if skip + accepted < block.samples().len() {
                self.retained = Some((block, skip + accepted));
            }
            if accepted != 0 {
                if let Some(witness) = &mut self.witness {
                    witness.accepted_frames =
                        witness.accepted_frames.saturating_add(accepted as u64);
                }
                if let Some(origin) = original_rx_ns {
                    self.confirm(deadline, origin, keys);
                }
            }
            if self.retained.is_some() {
                break;
            }
        }
        Ok(())
    }

    fn write(&mut self, samples: &[f32], expires: u64) -> Result<usize, ()> {
        if !self.allowed(expires) {
            return Ok(0);
        }
        self.endpoint
            .ingress
            .write_tagged(samples, self.generation, self.written, &[])
            .map_err(|_| ())
    }

    fn accepts_origin(&self, now: u64, origin: Option<u64>) -> bool {
        match origin {
            Some(origin) => {
                origin <= now
                    && now - origin < MAX_AGE
                    && origin > self.released_after_ns
                    && (self.sample_until != 0 || origin > self.last_original_rx_ns)
            }
            None => self.sample_until != 0 && now < self.sample_until,
        }
    }

    // A station change may race the native producer call. Only key the
    // exact epoch that qualified its accepted real prefix.
    fn confirm(&mut self, expires: u64, origin: u64, keys: &ReceiveStatus) {
        let local = self.endpoint.clock.now_ns();
        let clock = now_ns();
        let remaining = expires.saturating_sub(clock);
        if !self.allowed(expires) {
            self.release();
            return;
        }
        let signals = self.endpoint.ingress.signals();
        if origin > self.last_original_rx_ns {
            self.last_original_rx_ns = origin;
            self.watchdog_until = origin
                .saturating_add(SILENT_LOSS)
                .min(self.owner.lease.expires());
            signals.set_webrtc_silent_loss_deadline(
                local.saturating_add(self.watchdog_until.saturating_sub(clock)),
            );
        }
        signals.set_webrtc_deadline(local.saturating_add(remaining));
        signals.set_radio_keyed_at(true, self.epoch);
        self.sample_until = expires;
        if let Some(witness) = &mut self.witness {
            witness.confirmations += 1;
        }
        keys.observe(local / 1_000_000, true);
    }

    fn allowed(&self, expires: u64) -> bool {
        self.epoch & 1 == 0
            && self.endpoint.admitted()
            && self.endpoint.ingress.signals().receive_epoch() == self.epoch
            && now_ns() < expires
    }
}

#[cfg(test)]
mod tests;

// A retry retains at most one fixed-capacity PCM block after the SDK borrow ends.
struct OwnedSpan {
    position: u64,
    expires: u64,
    original_rx_ns: Option<u64>,
    frames: usize,
    pcm: [f32; FRAMES],
}

impl OwnedSpan {
    fn copy(block: Block<'_>) -> Self {
        let frames = block.samples().len();
        let mut pcm = [0.0; FRAMES];
        pcm[..frames].copy_from_slice(block.samples());
        Self {
            position: block.position(),
            expires: block.expires(),
            original_rx_ns: block.original_rx_ns(),
            frames,
            pcm,
        }
    }

    fn samples(&self) -> &[f32] {
        &self.pcm[..self.frames]
    }
}

#[cfg(test)]
thread_local! {
    static LOCAL_ADMISSION_TEST_WAIT: std::cell::RefCell<Option<(
        Arc<std::sync::Barrier>, Arc<std::sync::Barrier>,
    )>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static CONFIRM_READ_PAUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

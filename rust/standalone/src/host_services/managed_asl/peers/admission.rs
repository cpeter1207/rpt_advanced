//! One opt-in non-audio owner for the Product directory callback pair.
use super::{Authority, Proof, abi, callbacks};
use crate::iax::gateway::{Active, Caller, Listener, Route};
use std::{
    io,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{sync::oneshot, task::JoinHandle};

type Transfer = oneshot::Sender<(Route, Weak<()>)>;
type Authorize = dyn Fn(Authority, Caller, oneshot::Sender<Transfer>) -> Option<()> + Send + Sync;

/// Station-side admission for one independently selected gateway. The
/// Product proof stays on a single blocking thread throughout a poll.
/// Only the confirmed route queues can pass from the owner to this thread.
pub struct GatewayAdmission {
    authorize: Arc<Authorize>,
    pending: Option<JoinHandle<()>>,
}

impl GatewayAdmission {
    /// Check and copy the Product table for a host with queue-backed peers.
    /// A declined construction cancels the proof and retires the attachment.
    ///
    /// # Safety
    ///
    /// The table must be readable through its declared supported extent.
    /// Both callbacks must remain callable on a blocking thread until the
    /// owner has stopped accepting work and called [Self::drain]. The
    /// returned boxes must be the exact host peer type consumed by this
    /// Product instance. A native IAX handle cannot represent these queues.
    pub unsafe fn new<T>(
        table: *const abi::rptadv_asl_admission_v1,
        prepare: impl Fn(Authority, &Caller, Route) -> Option<Box<T>> + Send + Sync + 'static,
    ) -> Option<Self> {
        let table = unsafe { callbacks(table) }?;
        let authorize = move |local: Authority,
                              caller: Caller,
                              ready: oneshot::Sender<Transfer>| {
            (!ready.is_closed()).then_some(())?;
            let proof = Proof::capture(table, local, &caller.remote, &caller.source.to_string())?;
            let (offer, commit) = oneshot::channel();
            ready.send(offer).ok()?;
            // A refusal, timeout, or cancellation closes the only sender.
            // Never move the opaque proof across threads or over IPC.
            let (route, owner) = commit.blocking_recv().ok()?;
            route
                .audio
                .active(rptadv_gateway_pcm::now_ns())
                .then_some(())?;
            let wrapper = prepare(local, &caller, route)?;
            // Construction may have blocked while the station revoked this
            // route. Cancel the proof if the supervisor already retired it.
            let _live = owner.upgrade()?;
            // SAFETY: the constructor binds this factory to this host table.
            unsafe { proof.complete(wrapper) }
            Some(())
        };
        Some(Self {
            authorize: Arc::new(authorize),
            pending: None,
        })
    }

    async fn reserve(&mut self, local: Authority, caller: Caller) -> Option<Transfer> {
        // A cancelled resolver can outlive its control deadline. Fail
        // closed while it drains rather than queueing another callback.
        if self
            .pending
            .as_ref()
            .is_some_and(|work| !work.is_finished())
        {
            return None;
        }
        let authorize = self.authorize.clone();
        let (ready, response) = oneshot::channel();
        self.pending = Some(tokio::task::spawn_blocking(move || {
            authorize(local, caller, ready);
        }));
        response.await.ok()
    }

    async fn present(offer: Transfer, route: Route, current: impl Fn() -> bool) {
        if current() {
            let owner = Arc::new(());
            let _ = offer.send((route, Arc::downgrade(&owner)));
            while current() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    /// Complete one shared listener turn. The same independent Product
    /// reservation and proof are required for every new endpoint. Revocation
    /// and receipt processing continue on previously admitted routes.
    pub async fn poll(
        &mut self,
        listener: Listener,
        jitter_ms: [u32; 3],
        expires: u64,
        current: impl Fn(Authority) -> bool + Send + Sync + 'static,
    ) -> io::Result<Listener> {
        let live = Arc::new(current);
        let check = Arc::clone(&live);
        self.poll_selected(
            listener,
            jitter_ms,
            expires,
            move |local| check(local),
            move |local| live(local),
        )
        .await
    }

    pub(in super::super) async fn poll_selected(
        &mut self,
        listener: Listener,
        jitter_ms: [u32; 3],
        expires: u64,
        current: impl Fn(Authority) -> bool,
        publish: impl Fn(Authority) -> bool + Send + 'static,
    ) -> io::Result<Listener> {
        let current = &current;
        listener
            .listen(
                jitter_ms,
                expires,
                |local, caller| async move {
                    current(local).then_some(())?;
                    Some((local, self.reserve(local, caller).await?))
                },
                |(local, _)| current(*local),
                move |(local, offer), route| Self::present(offer, route, move || publish(local)),
            )
            .await
    }

    /// Complete one bounded admission attempt. Supervise any admitted
    /// endpoint until retirement. The station supplies its current
    /// nonblocking generation and ingress check. No audio callback waits
    /// for the worker, the directory resolver, or a Product operation.
    pub async fn listen(
        &mut self,
        active: Active,
        jitter_ms: [u32; 3],
        expires: u64,
        current: impl Fn(Authority) -> bool,
    ) -> io::Result<Active> {
        let local = active.authority()?;
        let current = &current;
        let (active, leg) = active
            .listen(
                jitter_ms,
                expires,
                |caller| async move {
                    current(local).then_some(())?;
                    self.reserve(local, caller).await
                },
                |_| current(local),
            )
            .await?;
        let Some((peer, offer)) = leg else {
            return Ok(active);
        };
        active
            .supervise(peer, |route| Self::present(offer, route, || current(local)))
            .await
    }

    /// Stop the selection before draining its last callback. Dropping an
    /// in-flight drain does not release its ownership of the outstanding job.
    pub async fn drain(&mut self) -> io::Result<()> {
        if let Some(work) = self.pending.as_mut() {
            let result = work.await;
            self.pending = None;
            result.map_err(io::Error::other)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

//! The frontend transaction owns the listener actor. Product keeps its
//! synchronous phase interface. No admission callback or station lock waits
//! for a control exchange, and media keeps moving between phase requests.
use super::*;
use crate::iax::gateway::{Gateway, Listener, ListenerAccount, Selection as Update};
use std::{ffi::OsString, io, sync::mpsc::sync_channel};
use tokio::sync::mpsc::{Receiver, Sender, channel};

#[cfg(test)]
mod tests;

pub(in super::super) fn select(
    flag: Option<OsString>,
) -> Result<Option<Gateway>, crate::runtime::RuntimeError> {
    match flag {
        None => Ok(None),
        Some(value) if value == "1" => Ok(Some(Gateway::systemd())),
        Some(_) => Err(crate::runtime::RuntimeError::Start),
    }
}

#[derive(Default)]
pub(super) struct Listeners {
    pub(super) native: crate::iax::managed::Listeners,
    remote: Option<Remote>,
    staged: Option<Update>,
}

fn candidate(job: &Selection) -> Result<Update, ()> {
    selection(job.attempt, job.basis, &job.next)
}

fn selection(ticket: NonZeroU64, basis: Option<NonZeroU64>, rows: &Rows) -> Result<Update, ()> {
    Update::new(
        ticket,
        basis,
        rows.values().map(|row| ListenerAccount {
            authority: row.authority,
            jitter_ms: row.delays.tuple(),
            codecs: row.codecs.clone(),
        }),
    )
    .map_err(|_| ())
}

impl Listeners {
    pub(super) fn remote(&self) -> bool {
        self.remote.is_some()
    }

    pub(super) fn stage(&mut self, job: &Selection) -> Result<(), ()> {
        self.staged = Some(candidate(job)?);
        Ok(())
    }

    pub(super) fn apply(
        &mut self,
        shared: &Arc<Shared>,
        job: &Selection,
        target: &Gateway,
    ) -> Result<(), ()> {
        if self.remote.is_none() {
            self.stage(job)?;
            let remote = Remote::new(shared.clone(), target.session())?;
            // The original preparation was dormant. No local socket has
            // been bound and a failed remote request must never bind one.
            self.native.reverse(job.attempt).map_err(|_| ())?;
            self.remote = Some(remote);
        }
        self.remote
            .as_ref()
            .unwrap()
            .request(Change::Apply(self.staged.take().ok_or(())?))
    }

    pub(super) fn publish(&mut self, ticket: NonZeroU64) -> Result<(), ()> {
        match &self.remote {
            Some(owner) => owner.request(Change::Publish(ticket)),
            None => self.native.publish(ticket).map_err(|_| ()),
        }
    }
    pub(super) fn reverse(&mut self, ticket: NonZeroU64) -> Result<(), ()> {
        match &self.remote {
            Some(owner) => owner.request(Change::Reverse(ticket)),
            None => self.native.reverse(ticket).map_err(|_| ()),
        }
    }
    pub(super) fn finish(&mut self, ticket: NonZeroU64) -> Result<(), ()> {
        match &self.remote {
            Some(owner) => owner.request(Change::Finish(ticket)),
            None => self.native.finish(ticket).map_err(|_| ()),
        }
    }
}

enum Change {
    Apply(Update),
    Publish(NonZeroU64),
    Reverse(NonZeroU64),
    Finish(NonZeroU64),
}

struct Request {
    change: Change,
    reply: std::sync::mpsc::SyncSender<bool>,
}

struct Remote {
    sender: Option<Sender<Request>>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

impl Remote {
    fn new(shared: Arc<Shared>, target: Gateway) -> Result<Self, ()> {
        let (sender, receiver) = channel(1);
        let thread = std::thread::Builder::new()
            .name("rpt-asl-listen".into())
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(serve(shared, target, receiver))
            })
            .map_err(|_| ())?;
        Ok(Self {
            sender: Some(sender),
            thread: Some(thread),
        })
    }

    fn request(&self, change: Change) -> Result<(), ()> {
        let (reply, receive) = sync_channel(1);
        self.sender
            .as_ref()
            .unwrap()
            .try_send(Request { change, reply })
            .map_err(|_| ())?;
        // Only the frontend thread waits. Product step continues to report
        // pending. Never replay an unconfirmed change.
        receive
            .recv_timeout(Duration::from_secs(8))
            .map_err(|_| ())?
            .then_some(())
            .ok_or(())
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.sender.take();
        let _ = self.thread.take().unwrap().join();
    }
}

// PID 1 disables this socket at more than six dispatches in a
// minute. Retain the last five attempts across successful rejoins and
// leave headroom for a separate station activation.
#[derive(Default)]
struct Activations([Option<tokio::time::Instant>; 5]);

impl Activations {
    fn earliest(&self, now: tokio::time::Instant) -> tokio::time::Instant {
        self.0[0].map_or(now, |oldest| now.max(oldest + Duration::from_secs(61)))
    }

    fn record(&mut self, now: tokio::time::Instant) {
        self.0.rotate_left(1);
        self.0[4] = Some(now);
    }
}

async fn serve(
    shared: Arc<Shared>,
    target: Gateway,
    mut requests: Receiver<Request>,
) -> io::Result<()> {
    let mut budget = Activations::default();
    budget.record(tokio::time::Instant::now());
    let mut listener = target.session().group().await?;
    let owners = Arc::new(());
    let mut renewal = tokio::time::interval(Duration::from_secs(5));
    renewal.tick().await;
    loop {
        let worker = listener.worker();
        let result = tokio::select! {
            biased;
            request=requests.recv()=>{
                let Some(Request{change,reply})=request else {
                    listener.withdraw().await?;
                    return Ok(());
                };
                let (next,accepted)=match change {
                    Change::Apply(update)=>listener.apply(update).await?,
                    Change::Publish(ticket)=>(listener.publish(ticket).await?,true),
                    Change::Reverse(ticket)=>(listener.reverse(ticket).await?,true),
                    Change::Finish(ticket)=>(listener.finish(ticket).await?,true),
                };
                reply.try_send(accepted).map_err(|_|io::ErrorKind::Interrupted)?;
                Ok(next)
            }
            _=renewal.tick()=>listener.observe().await,
            _=tokio::time::sleep(POLL_DELAY)=>{
                if let Some(mut admission)=peers::reserve_turn(&shared,&owners) {
                    let live=shared.clone();
                    admission.poll_selected(listener,[0;3],rptadv_gateway_pcm::now_ns()+4_000_000_000,
                        |local|peers::eligible(&shared,local),
                        move |_|live.lock().ingress
                    ).await
                } else {
                    listener.flush().await
                }
            }
        };
        // Transaction failures exit above. Only loss of a previously
        // committed listener can reach recovery here.
        listener = match result {
            Ok(next) => next,
            Err(error) => tokio::select! {
                biased;
                _=requests.recv()=>return Err(error),
                next=recover(&shared,&target,&owners,worker,error.kind(), &mut budget)=>next?,
            },
        };
    }
}

/// Reconstruct one committed selection on an empty, independent listener.
/// Never resend a call, proof, receipt, registrar credential, or operation
/// with uncertain effects. A refused bind must reverse before another try.
async fn recover(
    shared: &Shared,
    target: &Gateway,
    owners: &Arc<()>,
    retired: uuid::Uuid,
    reason: io::ErrorKind,
    budget: &mut Activations,
) -> io::Result<Listener> {
    use io::ErrorKind::*;
    match reason {
        UnexpectedEof | BrokenPipe | ConnectionReset | ConnectionAborted | TimedOut => {}
        _ => return Err(reason.into()),
    }
    let (ticket, callbacks) = {
        let state = shared.lock();
        (
            state.committed.ok_or(Interrupted)?,
            state.callbacks.ok_or(Interrupted)?,
        )
    };
    let current = || {
        let state = shared.lock();
        if state.shutdown
            || !state.ingress
            || state.pending.is_some()
            || state.committed != Some(ticket)
            || !state.matches_callbacks(callbacks)
        {
            return Err(io::Error::from(Interrupted));
        }
        Ok(state)
    };
    loop {
        let next = budget.earliest(tokio::time::Instant::now() + Duration::from_secs(1));
        tokio::time::sleep_until(next).await;
        // A blocking lookup or a Product wrapper can survive control EOF.
        // Neither an old proof nor a late detach may cross this boundary.
        if current()?.polling || Arc::strong_count(owners) != 1 {
            continue;
        }
        budget.record(tokio::time::Instant::now());
        let empty = match target.session().group().await {
            Ok(connection) => connection,
            Err(e)
                if matches!(
                    e.kind(),
                    NotFound
                        | ConnectionRefused
                        | TimedOut
                        | UnexpectedEof
                        | ConnectionReset
                        | BrokenPipe
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        };
        if empty.worker() == retired {
            return Err(PermissionDenied.into());
        }
        let rows = selection(ticket, None, &current()?.published).map_err(|_| InvalidInput)?;
        let (staged, applied) = empty.apply(rows).await?;
        if !applied {
            staged.reverse(ticket).await?.withdraw().await?;
            continue;
        }
        drop(current()?);
        let published = staged.publish(ticket).await?;
        drop(current()?);
        let active = published.finish(ticket).await?;
        drop(current()?);
        return Ok(active);
    }
}

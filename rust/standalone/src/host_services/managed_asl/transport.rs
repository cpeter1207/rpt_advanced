//! The frontend transaction owns the listener actor. Product keeps its
//! synchronous phase interface. No admission callback or station lock waits
//! for a control exchange, and media keeps moving between phase requests.
use super::*;
use crate::iax::gateway::{Gateway, ListenerAccount, Selection as Update};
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
    Update::new(
        job.attempt,
        job.basis,
        job.next.values().map(|row| ListenerAccount {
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

async fn serve(
    shared: Arc<Shared>,
    target: Gateway,
    mut requests: Receiver<Request>,
) -> io::Result<()> {
    let mut listener = target.group().await?;
    let mut renewal = tokio::time::interval(Duration::from_secs(5));
    renewal.tick().await;
    loop {
        tokio::select! {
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
                listener=next;
                reply.try_send(accepted).map_err(|_|io::ErrorKind::Interrupted)?;
            }
            _=renewal.tick()=>listener=listener.observe().await?,
            _=tokio::time::sleep(POLL_DELAY)=>{
                listener=if let Some(mut admission)=peers::reserve_turn(&shared) {
                    let live=shared.clone();
                    admission.poll_selected(listener,[0;3],rptadv_gateway_pcm::now_ns()+4_000_000_000,
                        |local|peers::eligible(&shared,local),
                        move |_|live.lock().ingress
                    ).await?
                } else {
                    listener.flush().await?
                };
            }
        }
    }
}

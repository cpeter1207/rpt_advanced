//! One ordered control stream. Descriptor pumps remain independent of
//! listener admission, directory lookups and other endpoints' playout edits.
use super::{
    Active, Authority, Caller, Duration, ErrorKind, Gateway, RegistrarState, Route, io, playout,
    pump,
};
use tokio::task::JoinSet;
use uuid::Uuid;

const CAPACITY: usize = 16;

/// Shared incoming selection with bounded per-call lifetimes. Drive this
/// from the non-audio owner. Loss of the single control grant retires all
/// attached queues and never authorizes a replacement listener.
pub struct Listener {
    pub(super) active: Active,
    slots: Vec<Slot>,
    pumps: JoinSet<u64>,
}

struct Slot {
    endpoint: Uuid,
    generation: u64,
    edit: u64,
    changes: playout::Receiver,
}

impl Active {
    /// Opt a fresh listener into concurrent scheduled incoming calls.
    /// An existing finite or dial-only selection cannot switch profiles.
    pub fn shared(mut self) -> io::Result<Listener> {
        if self.session.owner.dial_only || self.session.sequence != 0 {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.session.shared = true;
        Ok(Listener {
            active: self.with_scheduled(),
            slots: Vec::new(),
            pumps: JoinSet::new(),
        })
    }
}

impl Listener {
    pub(crate) fn worker(&self) -> Uuid {
        self.active.session.worker
    }

    /// The registrar state last reported on activation or observation.
    pub fn registration(&self) -> Option<RegistrarState> {
        self.active.registration()
    }

    /// Complete pending playout changes and refresh the account receipt.
    pub async fn observe(self) -> io::Result<Self> {
        let mut listener = self.flush().await?;
        listener.active = listener.active.observe().await?;
        Ok(listener)
    }

    /// Close the media paths before releasing the worker's listener.
    pub async fn withdraw(mut self) -> io::Result<Gateway> {
        self.pumps.shutdown().await;
        self.slots.clear();
        self.active.withdraw().await
    }

    pub(crate) async fn flush(mut self) -> io::Result<Self> {
        while let Some(result) = self.pumps.try_join_next() {
            let retired = result.map_err(io::Error::other)?;
            self.slots.retain(|slot| slot.generation != retired);
        }
        // One immutable tuple per live leg. Neither the order in which
        // calls arrived nor another leg's id can identify this change.
        for slot in &mut self.slots {
            if let Some(command) = slot.changes.poll() {
                slot.edit = slot.edit.checked_add(1).ok_or(ErrorKind::InvalidInput)?;
                self.active = self
                    .active
                    .edit(slot.endpoint, slot.generation, slot.edit, command)
                    .await?;
            }
        }
        Ok(self)
    }

    pub(crate) async fn listen<
        P: Send + 'static,
        F: Future<Output = Option<P>>,
        R: Future<Output = ()> + Send + 'static,
    >(
        self,
        jitter_ms: [u32; 3],
        expires: u64,
        authorize: impl FnOnce(Authority, Caller) -> F,
        current: impl FnMut(&P) -> bool,
        publish: impl FnOnce(P, Route) -> R + Send + 'static,
    ) -> io::Result<Self> {
        let mut listener = self.flush().await?;
        if listener.slots.len() >= CAPACITY {
            tokio::time::sleep(Duration::from_millis(20)).await;
            listener.active = listener.active.observe().await?;
            return Ok(listener);
        }
        let (active, leg) = listener
            .active
            .listen_on(jitter_ms, expires, authorize, current)
            .await?;
        listener.active = active;
        if let Some((peer, proof)) = leg {
            let (worker, route, changes) = listener.active.adopt(peer)?;
            let generation = route.generation;
            listener.slots.push(Slot {
                endpoint: route.endpoint,
                generation,
                edit: 0,
                changes: changes.ok_or(ErrorKind::InvalidData)?,
            });
            listener.pumps.spawn(async move {
                pump(worker, route, move |route| publish(proof, route)).await;
                generation
            });
        }
        Ok(listener)
    }
}

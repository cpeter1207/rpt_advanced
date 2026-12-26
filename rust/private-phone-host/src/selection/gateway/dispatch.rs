//! One controller-side owner retains every authorized account session. A
//! failed transition never publishes a partial new registry. The existing
//! Product ticket decides whether to reverse the selection.
use super::*;
#[cfg(feature = "native-fixtures")]
use crate::selection::Providers;
use crate::selection::Rows;
use std::{sync::Mutex, thread};

struct Slot {
    row: Option<Option<Arc<PreparedAccount>>>,
    endpoint: Endpoint,
    observed: Observed,
    commands: SyncSender<Request>,
    stop: Arc<AtomicBool>,
    task: Option<thread::JoinHandle<Result<(), Error>>>,
}

impl Slot {
    fn open(root: &Endpoint) -> Result<Self, Error> {
        let endpoint = Endpoint {
            lease: Arc::default(),
            ..root.clone()
        };
        let child = endpoint.clone();
        let observed = Arc::new(Mutex::new(BTreeMap::new()));
        let actual = Arc::clone(&observed);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let (commands, receiver) = std::sync::mpsc::sync_channel(1);
        let task = thread::Builder::new()
            .name("rpt-phone-account".into())
            .spawn(move || child.serve_account(receiver, stopping, actual))
            .map_err(|_| Error::Provider)?;
        Ok(Self {
            row: Some(None),
            endpoint,
            observed,
            commands,
            stop,
            task: Some(task),
        })
    }

    fn selects(&self, next: Option<&Arc<PreparedAccount>>) -> bool {
        match (self.row.as_ref(), next) {
            (Some(Some(live)), Some(next)) => Arc::ptr_eq(live, next),
            (Some(None), None) => true,
            _ => false,
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

type Slots = BTreeMap<String, Slot>;

/// The observer and dial leases come from exact row receipts, never from the
/// authored account table. Before applying, hide only changed authorities.
fn publish(
    root: &Endpoint,
    observed: &Observed,
    confirmed: &Rows,
    desired: Option<&Rows>,
    slots: &Slots,
) -> Result<(), Error> {
    let mut status = BTreeMap::new();
    let mut leases = BTreeMap::new();
    for (id, row) in confirmed {
        if desired.is_some_and(|desired| !desired.get(id).is_some_and(|n| Arc::ptr_eq(row, n))) {
            continue;
        }
        let Some(slot) = slots.get(id).filter(|slot| slot.selects(Some(row))) else {
            continue;
        };
        let worker = slot.observed.lock().map_err(|_| Error::Provider)?;
        if let Some(&(generation, 2)) = worker
            .get(id)
            .filter(|(generation, _)| *generation == row.generation())
        {
            let lease = slot.endpoint.lease()?;
            if !lease.is_nil() {
                status.insert(id.clone(), (generation, 2));
                leases.insert(id.clone(), lease);
            }
        }
    }
    *root.leases.lock().map_err(|_| Error::Provider)? = leases;
    *observed.lock().map_err(|_| Error::Provider)? = status;
    Ok(())
}

fn apply(root: &Endpoint, slots: &mut Slots, desired: &Rows) -> Result<(), Error> {
    let deadline = Instant::now() + TRANSFER;
    for id in desired
        .keys()
        .filter(|id| !slots.contains_key(*id))
        .cloned()
        .collect::<Vec<_>>()
    {
        slots.insert(id, Slot::open(root)?);
    }
    let mut outstanding = Vec::new();
    let mut failed = false;
    // All independent process transitions start before any completion wait.
    for (id, slot) in &mut *slots {
        let next = desired.get(id);
        if slot.selects(next) {
            continue;
        }
        let mut selection = Rows::new();
        if let Some(row) = next {
            selection.insert(id.clone(), Arc::clone(row));
        }
        let (result, done) = std::sync::mpsc::sync_channel(1);
        if slot
            .commands
            .try_send(Request::Select {
                rows: selection,
                #[cfg(feature = "native-fixtures")]
                providers: Providers::default(),
                result,
            })
            .is_err()
        {
            failed = true;
            continue;
        }
        // The in-flight owner is no longer publishable, even on timeout.
        slot.row = None;
        outstanding.push((id.clone(), done, next.cloned()));
    }
    for (id, done, next) in outstanding {
        if matches!(
            done.recv_timeout(deadline.saturating_duration_since(Instant::now())),
            Ok(Ok(()))
        ) {
            slots.get_mut(&id).expect("pending session slot").row = Some(next);
            if !desired.contains_key(&id) {
                slots.remove(&id);
            }
        } else {
            failed = true;
        }
    }
    if failed { Err(Error::Provider) } else { Ok(()) }
}

/// Consume one request, returning the exact original dial only on backpressure.
fn dispatch(
    owner: &Endpoint,
    observed: &Observed,
    confirmed: &mut Rows,
    slots: &mut Slots,
    request: Request,
) -> Result<Option<Request>, Error> {
    match request {
        Request::Select { rows, result, .. } => {
            publish(owner, observed, confirmed, Some(&rows), slots)?;
            let outcome = apply(owner, slots, &rows);
            if outcome.is_ok() {
                *confirmed = rows;
            }
            publish(owner, observed, confirmed, None, slots)?;
            let _ = result.send(outcome);
        }
        Request::Dial {
            ref account,
            ref port,
            generation,
            lease,
            ref result,
            ..
        } => {
            let route = slots.get(account).filter(|slot| {
                slot.row
                    .as_ref()
                    .and_then(Option::as_ref)
                    .is_some_and(|row| {
                        row.generation() == generation && row.port_id().to_string() == *port
                    })
                    && slot
                        .endpoint
                        .lease()
                        .is_ok_and(|active| active == lease && !active.is_nil())
            });
            let failed = result.clone();
            if let Some(slot) = route {
                match slot.commands.try_send(request) {
                    Ok(()) => return Ok(None),
                    // Return the exact original grant and reply on backpressure.
                    Err(std::sync::mpsc::TrySendError::Full(request)) => return Ok(Some(request)),
                    Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {}
                }
            }
            let _ = failed.send(DialReply::Final(Err(Error::Retired)));
        }
    }
    Ok(None)
}

pub(super) fn run(
    owner: Endpoint,
    receiver: Receiver<Request>,
    stop: Arc<AtomicBool>,
    observed: Observed,
) -> Result<(), Error> {
    let mut slots = Slots::new();
    let mut confirmed = Rows::new();
    let mut deferred = None;
    while !stop.load(Ordering::Acquire) {
        if let Some(request) = deferred.take() {
            deferred = dispatch(&owner, &observed, &mut confirmed, &mut slots, request)?;
            if deferred.is_some() {
                // Keep one request in flight at this boundary. The original
                // capacity-one station mailbox retains further backpressure.
                publish(&owner, &observed, &confirmed, None, &slots)?;
                thread::sleep(POLL);
                continue;
            }
        }
        match receiver.recv_timeout(POLL) {
            Ok(request) => {
                deferred = dispatch(&owner, &observed, &mut confirmed, &mut slots, request)?;
            }
            Err(RecvTimeoutError::Timeout) => {
                publish(&owner, &observed, &confirmed, None, &slots)?;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    publish(&owner, &observed, &Rows::new(), None, &slots)?;
    // Signal every independent owner before joining any hung transport.
    for slot in slots.values() {
        slot.stop.store(true, Ordering::Release);
    }
    Ok(())
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;

//! One bounded private account worker and the exact native transition it owns.
use crate::{
    Error, JitterProvider,
    accounts::Route,
    calls::{PrivateCall, SipPhones},
    phone::{PreparedAccount, Protocol},
    sip_provider::Provider,
};
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Private adapter paths selected by the frontend's existing installed-provider owner.
pub struct NativePaths {
    pub sip: PathBuf,
    pub jitter: PathBuf,
    pub iax: PathBuf,
    pub g711: PathBuf,
}
#[derive(Default, Clone)]
struct Providers {
    sip: Option<Arc<Provider>>,
    iax: Option<crate::iax::IaxClient>,
}
impl Providers {
    fn require(&mut self, paths: &NativePaths, rows: &Rows) -> Result<(), Error> {
        for row in rows.values() {
            match row.protocol() {
                Protocol::Sip if self.sip.is_none() => {
                    let provider =
                        unsafe { Provider::load(&paths.sip) }.map_err(|_| Error::Provider)?;
                    self.sip = Some(provider);
                }
                Protocol::Iax2 => {
                    if self.iax.is_none() {
                        self.iax = Some(
                            crate::iax::IaxClient::open(&paths.iax, &paths.g711)
                                .map_err(|_| Error::Provider)?,
                        );
                    }
                    if !self
                        .iax
                        .as_ref()
                        .is_some_and(|c| c.supports(row.jitter_ms()))
                    {
                        return Err(Error::Provider);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}
type Rows = BTreeMap<String, Arc<PreparedAccount>>;

/// The signaling owner delivers a uniquely authenticated transport to its frontend.
/// Failure to transfer drops the call and initiates native retirement.
pub type Incoming = Arc<dyn Fn(PrivateCall) + Send + Sync>;

pub(crate) enum DialReply {
    Final(Result<PrivateCall, Error>),
    Iax(crate::iax::DialHandoff),
}

enum Request {
    Select {
        rows: Rows,
        providers: Providers,
        result: SyncSender<Result<(), Error>>,
    },
    Dial {
        port: String,
        account: String,
        generation: u64,
        destination: String,
        progress: Arc<crate::progress::Progress>,
        cancel: Arc<std::sync::atomic::AtomicBool>,
        result: SyncSender<DialReply>,
    },
}
struct PendingSelection {
    started: Instant,
    rows: Rows,
    result: SyncSender<Result<(), Error>>,
}

impl PendingSelection {
    fn outcome(
        &self,
        table: &BTreeMap<String, (u64, u32)>,
        iax_ready: bool,
        iax_service: Result<(), Error>,
        sip_ready: Result<bool, &Error>,
    ) -> Option<Result<(), Error>> {
        let complete = iax_ready
            && sip_ready == Ok(true)
            && self.rows.len() == table.len()
            && self
                .rows
                .iter()
                .all(|(id, row)| table.get(id) == Some(&(row.generation(), 2)));
        if complete {
            Some(Ok(()))
        } else if iax_service.is_err()
            || sip_ready.is_err()
            || table.values().any(|(_, state)| *state == 4)
            || self.started.elapsed() >= Duration::from_secs(70)
        {
            Some(Err(Error::Provider))
        } else {
            None
        }
    }
}

struct PendingDial {
    native: crate::calls::Outgoing,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    result: SyncSender<DialReply>,
}
/// One frontend-owned request. A full worker mailbox leaves its exact command here.
pub struct DialAttempt {
    pub(crate) progress: Arc<crate::progress::Progress>,
    port: [u8; 16],
    account: [u8; 16],
    generation: u64,
    requests: SyncSender<Request>,
    command: Option<Request>,
    result: Receiver<DialReply>,
    iax: Option<crate::iax::DialHandoff>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl DialAttempt {
    fn advance(&mut self) -> Result<Option<PrivateCall>, Error> {
        if let Some(command) = self.command.take() {
            match self.requests.try_send(command) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(command)) => {
                    self.command = Some(command);
                    return Ok(None);
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return Err(Error::Provider),
            }
        }
        if let Some(handoff) = &mut self.iax {
            if !handoff.submit()? {
                return Ok(None);
            }
            self.iax = None;
        }
        match self.result.try_recv() {
            Ok(DialReply::Final(result)) => result.map(Some),
            Ok(DialReply::Iax(handoff)) => {
                self.iax = Some(handoff);
                Ok(None)
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(Error::Provider),
        }
    }

    /// Poll on the selected host. An answer transfers only under its original account.
    pub fn poll(&mut self, host: &PhoneHost) -> Result<Option<PrivateCall>, Error> {
        let (port, account, generation) = (self.port, self.account, self.generation);
        self.poll_with_readiness(|| host.observe(&port, &account, generation))
    }

    fn poll_with_readiness(
        &mut self,
        mut observed: impl FnMut() -> Result<u32, Error>,
    ) -> Result<Option<PrivateCall>, Error> {
        if observed()? != 2 {
            return Err(Error::Retired);
        }
        let call = self.advance()?;
        if call.is_some() && observed()? != 2 {
            return Err(Error::Retired);
        }
        Ok(call)
    }
}

impl Drop for DialAttempt {
    fn drop(&mut self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

struct Worker {
    requests: SyncSender<Request>,
    providers: Providers,
    finished: Option<JoinHandle<Result<(), Error>>>,
    departed: Receiver<()>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    retired_uncertain: bool,
    live_jitter: bool,
    observed: Arc<Mutex<BTreeMap<String, (u64, u32)>>>,
}

fn record_registrations(
    observed: &mut BTreeMap<String, (u64, u32)>,
    iax: Vec<(String, u64, u32)>,
    sip: Result<&[(String, crate::sip_provider::Status)], &Error>,
) {
    observed.clear();
    observed.extend(
        iax.into_iter()
            .map(|(account, generation, status)| (account, (generation, status))),
    );
    if let Ok(registrations) = sip {
        for (account, status) in registrations {
            let state = match status.state {
                0 | 1 => 1,
                2 => 2,
                3 | 6 => 3,
                4 | 7 => 0,
                _ => 4,
            };
            observed.insert(account.clone(), (status.generation, state));
        }
    }
}

impl Worker {
    fn open(paths: &NativePaths, incoming: Incoming) -> Result<Self, Error> {
        let jitter = unsafe { JitterProvider::load(&paths.jitter) }?;

        let live_jitter = jitter.live_update;
        let (requests, receiver) = mpsc::sync_channel(1);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let halted = Arc::clone(&stop);
        let observed = Arc::new(Mutex::new(BTreeMap::new()));
        let snapshot = Arc::clone(&observed);
        // The last local drops on every worker return or unwind, after native owners.
        let (departure, departed) = mpsc::channel::<()>();
        let finished = thread::Builder::new()
            .name("rpt-private-accounts".into())
            .spawn(move || {
                let _departure = departure;
                let mut pending: Option<PendingSelection> = None;
                let mut routes = BTreeMap::<String, Arc<Route>>::new();
                let mut outgoing = Vec::<PendingDial>::new();
                let mut sip: Option<SipPhones> = None;
                let mut iax = crate::iax::Bank::default();
                let mut iax_client = None;
                while !halted.load(std::sync::atomic::Ordering::Acquire) {
                    match receiver.recv_timeout(Duration::from_millis(10)) {
                        Ok(Request::Select {
                            rows,
                            providers,
                            result,
                        }) => {
                            // The sole sender of selections holds the current ticket
                            // until this worker takes its pending receipt and replies.
                            // Resolution stays off both transport executors.
                            let next = resolve(&rows, &routes).and_then(|next| {
                                if sip.is_none()
                                    && let Some(provider) = providers.sip
                                {
                                    sip = Some(SipPhones::new(provider, Arc::clone(&jitter))?);
                                }
                                if let Some(provider) = providers.iax {
                                    iax_client = Some(provider);
                                }
                                let mut sip_routes = Vec::new();
                                let mut iax_routes = BTreeMap::new();
                                for (key, route) in &next {
                                    match route.account.protocol() {
                                        Protocol::Sip => sip_routes.push(Arc::clone(route)),
                                        Protocol::Iax2 => {
                                            iax_routes.insert(key.clone(), Arc::clone(route));
                                        }
                                    }
                                }
                                if let Some(sip) = &mut sip {
                                    sip.select(&sip_routes)?;
                                }
                                iax.select(iax_routes)?;
                                Ok(next)
                            });
                            match next {
                                Ok(next) => {
                                    routes = next;
                                    pending = Some(PendingSelection {
                                        started: Instant::now(),
                                        rows,
                                        result,
                                    });
                                }
                                Err(error) => {
                                    let _ = result.send(Err(error));
                                }
                            }
                        }
                        Ok(Request::Dial {
                            port,
                            account,
                            generation,
                            destination,
                            progress,
                            cancel,
                            result,
                        }) => {
                            if routes
                                .get(&account)
                                .is_some_and(|r| r.account.protocol() == Protocol::Iax2)
                            {
                                let reply = match iax.dial(
                                    &port,
                                    &account,
                                    generation,
                                    destination,
                                    cancel,
                                    result.clone(),
                                ) {
                                    Ok(handoff) => DialReply::Iax(handoff),
                                    Err(error) => DialReply::Final(Err(error)),
                                };
                                let _ = result.send(reply);
                            } else if cancel.load(std::sync::atomic::Ordering::Acquire) {
                                let _ = result.send(DialReply::Final(Err(Error::Retired)));
                            } else {
                                let start = outgoing
                                    .try_reserve(1)
                                    .or(Err(Error::Provider))
                                    .and(sip.as_ref().ok_or(Error::Provider))
                                    .and_then(|s| {
                                        s.originate_with_progress(
                                            &port,
                                            &account,
                                            generation,
                                            &destination,
                                            progress,
                                        )
                                    });
                                match start {
                                    Ok(native) => outgoing.push(PendingDial {
                                        native,
                                        cancel,
                                        result,
                                    }),
                                    Err(error) => {
                                        let _ = result.send(DialReply::Final(Err(error)));
                                    }
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                    let serviced = iax.service(iax_client.as_ref(), &jitter, &incoming);
                    let (iax_ready, iax_states) = iax.states();
                    let sip_state = sip
                        .as_ref()
                        .map_or_else(|| Ok((true, Vec::new())), SipPhones::observe);
                    let mut table = snapshot.lock().map_err(|_| Error::Provider)?;
                    record_registrations(
                        &mut table,
                        iax_states,
                        sip_state.as_ref().map(|(_, entries)| entries.as_slice()),
                    );
                    let sip_ready = sip_state.as_ref().map(|(ready, _)| *ready);
                    let resolution = pending
                        .as_ref()
                        .and_then(|plan| plan.outcome(&table, iax_ready, serviced, sip_ready));
                    if let Some(outcome) = resolution {
                        let sender = pending
                            .take()
                            .expect("observed outstanding selection")
                            .result;
                        let _ = sender.send(outcome);
                    }
                    drop(table);
                    outgoing.retain_mut(|dial| {
                        if dial.cancel.load(std::sync::atomic::Ordering::Acquire) {
                            return false;
                        }
                        let result = match dial.native.poll() {
                            Ok(None) => return true,
                            Ok(Some(call)) => Ok(call),
                            Err(error) => Err(error),
                        };
                        let _ = dial.result.send(DialReply::Final(result));
                        false
                    });
                    // The product independently authorizes this exact installed account
                    // before any prompt or mailbox lookup. Call only after dropping all maps.
                    if let Some(sip) = &sip
                        && let Ok(Some(call)) = sip.incoming()
                    {
                        incoming(call);
                    }
                }
                if !iax.empty() {
                    return Err(Error::Provider);
                }
                sip.as_mut().map_or(Ok(()), SipPhones::stop)
            })
            .map_err(|_| Error::Provider)?;
        Ok(Self {
            requests,
            live_jitter,
            providers: Providers::default(),
            finished: Some(finished),
            departed,
            stop,
            observed,
            retired_uncertain: false,
        })
    }
    fn select(&self, rows: Rows) -> Result<Option<Receiver<Result<(), Error>>>, Error> {
        let (result, rx) = mpsc::sync_channel(1);
        match self.requests.try_send(Request::Select {
            rows,
            result,
            providers: self.providers.clone(),
        }) {
            Ok(()) => Ok(Some(rx)),
            Err(mpsc::TrySendError::Full(_)) => Ok(None),
            Err(mpsc::TrySendError::Disconnected(_)) => Err(Error::Provider),
        }
    }
    fn stop(&mut self, wait: Duration) -> Result<bool, Error> {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if self.finished.as_ref().is_some_and(|job| !job.is_finished())
            && (wait.is_zero()
                || matches!(
                    self.departed.recv_timeout(wait),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ))
        {
            return Ok(false);
        }
        if let Some(job) = self.finished.take() {
            self.retired_uncertain = !matches!(job.join(), Ok(Ok(())));
        }
        if self.retired_uncertain {
            Err(Error::Provider)
        } else {
            Ok(true)
        }
    }
}

fn resolve(
    rows: &Rows,
    old: &BTreeMap<String, Arc<Route>>,
) -> Result<BTreeMap<String, Arc<Route>>, Error> {
    let mut next = BTreeMap::new();
    for (id, row) in rows {
        let retained = old
            .get(id)
            .filter(|route| route.generation() == row.generation());
        let route = if let Some(previous) = retained {
            if !previous.account.same_registration(row) {
                return Err(Error::Input);
            }
            if previous.account.jitter_ms() == row.jitter_ms() {
                Arc::clone(previous)
            } else {
                // Policy changes reuse the resolved registrar and the existing native account.
                Arc::new(Route::new(Arc::clone(row), previous.remote()).ok_or(Error::Input)?)
            }
        } else {
            let (host, port) = row.endpoint();
            let host = host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(host);
            let route = match host.parse::<IpAddr>() {
                Ok(ip) => {
                    Route::new(Arc::clone(row), SocketAddr::new(ip, port)).ok_or(Error::Input)?
                }
                Err(_) => (host, port)
                    .to_socket_addrs()
                    .map_err(|_| Error::Provider)?
                    .find_map(|address| Route::new(Arc::clone(row), address))
                    .ok_or(Error::Provider)?,
            };
            Arc::new(route)
        };
        next.insert(id.clone(), route);
    }
    Ok(next)
}

struct WaitingSelection {
    submitted: Instant,
    result: Receiver<Result<(), Error>>,
}

enum Phase {
    Dormant,
    Applying(WaitingSelection),
    Applied,
    Reversing(WaitingSelection),
    Reversed,
    FailedApply,
    FailedReverse,
}
struct Ticket {
    id: usize,
    next: Rows,
    phase: Phase,
}
struct State {
    worker: Option<Worker>,
    ticket: Option<Ticket>,
    selected: Rows,
    stopping: bool,
}

/// Per-frontend participant. A ticket identity is a checked opaque integer and is never dereferenced.
pub struct PhoneHost {
    paths: NativePaths,
    incoming: Incoming,
    state: Mutex<State>,
}
impl PhoneHost {
    /// Inert until a complete native private selection is prepared.
    pub fn new(paths: NativePaths, incoming: Incoming) -> Self {
        Self {
            paths,
            incoming,
            state: Mutex::new(State {
                worker: None,
                ticket: None,
                selected: Rows::new(),
                stopping: false,
            }),
        }
    }
    /// Copy checks are complete before allocating a new native owner. No registration starts here.
    pub fn prepare(&self, rows: Vec<PreparedAccount>) -> Result<usize, Error> {
        static LAST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let mut state = self.state.lock().map_err(|_| Error::Provider)?;
        if state.stopping || state.ticket.is_some() {
            return Err(Error::Retired);
        }
        let mut next = Rows::new();
        for record in rows {
            let id = record.account_id().to_string();
            let row = if let Some(old) = state
                .selected
                .get(&id)
                .filter(|r| r.generation() == record.generation())
            {
                if !old.same_registration(&record) {
                    return Err(Error::Input);
                }
                if old.jitter_ms() == record.jitter_ms() {
                    Arc::clone(old)
                } else {
                    let owner = state.worker.as_ref().ok_or(Error::Retired)?;
                    if !owner.live_jitter
                        || (record.protocol() == Protocol::Iax2
                            && !owner
                                .providers
                                .iax
                                .as_ref()
                                .is_some_and(|client| client.supports_live_policy()))
                    {
                        return Err(Error::Provider);
                    }
                    Arc::new(record)
                }
            } else {
                Arc::new(record)
            };
            if next.insert(id, row).is_some() {
                return Err(Error::Input);
            }
        }
        let worker = match &mut state.worker {
            Some(worker) => worker,
            None => state
                .worker
                .insert(Worker::open(&self.paths, Arc::clone(&self.incoming))?),
        };
        worker.providers.require(&self.paths, &next)?;
        let id = LAST
            .fetch_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |n| n.checked_add(1),
            )
            .map_err(|_| Error::Provider)?
            + 1;
        state.ticket = Some(Ticket {
            id,
            next,
            phase: Phase::Dormant,
        });
        Ok(id)
    }
    /// Begin or poll the exact selection. A reversal never races a still-running native apply.
    pub fn drive(&self, id: usize, reverse: bool) -> Result<bool, Error> {
        let mut state = self.state.lock().map_err(|_| Error::Provider)?;
        let State {
            worker,
            ticket,
            selected,
            ..
        } = &mut *state;
        let plan = ticket
            .as_mut()
            .filter(|p| p.id == id)
            .ok_or(Error::Retired)?;
        if let Phase::Applying(waiting) | Phase::Reversing(waiting) = &plan.phase {
            let terminal = match waiting.result.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty)
                    if waiting.submitted.elapsed() >= Duration::from_secs(75) =>
                {
                    return Err(Error::Provider);
                }
                Err(TryRecvError::Empty) => return Ok(false),
                Err(TryRecvError::Disconnected) => Err(Error::Provider),
            };
            plan.phase = match (matches!(plan.phase, Phase::Reversing(_)), terminal.is_ok()) {
                (false, true) => Phase::Applied,
                (false, false) => Phase::FailedApply,
                (true, true) => Phase::Reversed,
                (true, false) => Phase::FailedReverse,
            };
        }
        let rows = match (reverse, &plan.phase) {
            (false, Phase::Applied) | (true, Phase::Reversed) => return Ok(true),
            (true, Phase::Dormant) => {
                plan.phase = Phase::Reversed;
                return Ok(true);
            }
            (false, Phase::Dormant) => plan.next.clone(),
            (true, Phase::Applied | Phase::FailedApply) => selected.clone(),
            _ => return Err(Error::Provider),
        };
        let Some(reply) = worker.as_ref().ok_or(Error::Provider)?.select(rows)? else {
            return Ok(false);
        };
        let waiting = WaitingSelection {
            submitted: Instant::now(),
            result: reply,
        };
        plan.phase = if reverse {
            Phase::Reversing(waiting)
        } else {
            Phase::Applying(waiting)
        };
        Ok(false)
    }
    /// Observe only the exact registered resource within an actually selected native table.
    pub fn observe(
        &self,
        port: &[u8; 16],
        account: &[u8; 16],
        generation: u64,
    ) -> Result<u32, Error> {
        let state = self.state.lock().map_err(|_| Error::Provider)?;
        let id = uuid::Uuid::from_bytes(*account).to_string();
        let rows = match &state.ticket {
            Some(plan) if matches!(plan.phase, Phase::Applied) => &plan.next,
            _ => &state.selected,
        };
        if !rows
            .get(&id)
            .is_some_and(|r| r.port_id().as_bytes() == port && r.generation() == generation)
        {
            return Err(Error::Retired);
        }
        let observed = state
            .worker
            .as_ref()
            .ok_or(Error::Provider)?
            .observed
            .lock()
            .map_err(|_| Error::Provider)?;
        observed
            .get(&id)
            .filter(|(actual, _)| *actual == generation)
            .map(|(_, s)| *s)
            .ok_or(Error::Retired)
    }
    /// Reserve one pending request on the selected registration without waiting for the worker.
    pub fn begin_dial(
        &self,
        port: [u8; 16],
        account: [u8; 16],
        generation: u64,
        destination: &str,
    ) -> Result<DialAttempt, Error> {
        if self.observe(&port, &account, generation)? != 2 {
            return Err(Error::Retired);
        }
        let requests = self
            .state
            .lock()
            .map_err(|_| Error::Provider)?
            .worker
            .as_ref()
            .ok_or(Error::Provider)?
            .requests
            .clone();
        let (result, receiver) = mpsc::sync_channel(1);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let progress = Arc::new(crate::progress::Progress::default());
        let command = Request::Dial {
            progress: Arc::clone(&progress),
            port: uuid::Uuid::from_bytes(port).to_string(),
            account: uuid::Uuid::from_bytes(account).to_string(),
            generation,
            destination: destination.to_owned(),
            cancel: Arc::clone(&cancel),
            result,
        };
        Ok(DialAttempt {
            port,
            account,
            generation,
            requests,
            command: Some(command),
            result: receiver,
            iax: None,
            cancel,
            progress,
        })
    }
    /// Consume the ticket only after the native forward or reverse transition has finished.
    pub fn release(&self, id: usize) -> Result<(), Error> {
        let mut state = self.state.lock().map_err(|_| Error::Provider)?;
        let plan = state
            .ticket
            .as_ref()
            .filter(|p| p.id == id)
            .ok_or(Error::Retired)?;
        if !matches!(
            plan.phase,
            Phase::Applied | Phase::Dormant | Phase::Reversed
        ) {
            return Err(Error::Provider);
        }
        let plan = state.ticket.take().expect("verified current ticket");
        if matches!(plan.phase, Phase::Applied) {
            state.selected = plan.next;
        }
        Ok(())
    }
    /// Stop only after the product has confirmed withdrawal of every private row.
    pub fn stop(&self) -> Result<bool, Error> {
        self.stop_within(Duration::ZERO)
    }

    /// Wait at most the supplied interval for a withdrawn account worker to leave
    /// its native service loop, then join it. An active selection or an unresolved
    /// withdrawal retains the worker and returns pending immediately.
    pub fn stop_within(&self, wait: Duration) -> Result<bool, Error> {
        let mut state = self.state.lock().map_err(|_| Error::Provider)?;
        if state.ticket.is_some() || !state.selected.is_empty() {
            return Ok(false);
        }
        state.stopping = true;
        if let Some(worker) = &mut state.worker
            && !worker.stop(wait)?
        {
            return Ok(false);
        }
        state.worker = None;
        Ok(true)
    }
}

#[cfg(test)]
pub(crate) mod dial_tests {
    use super::*;
    use crate::phone::AccountRow;

    pub(crate) fn a_final_call_is_rejected_when_readiness_changes(
        host: &PhoneHost,
        call: PrivateCall,
    ) {
        let (port, account, _) = call.identity();
        let port = uuid::Uuid::parse_str(port).unwrap();
        let account = uuid::Uuid::parse_str(account).unwrap();
        let mut attempt = host
            .begin_dial(
                *port.as_bytes(),
                *account.as_bytes(),
                call.generations().0,
                "741",
            )
            .unwrap();
        let Some(Request::Dial { result, .. }) = attempt.command.take() else {
            panic!("expected a dial awaiting its worker");
        };
        assert!(result.send(DialReply::Final(Ok(call))).is_ok());
        let mut observed = [2, 1].into_iter();
        assert!(matches!(
            attempt.poll_with_readiness(|| Ok(observed.next().unwrap())),
            Err(Error::Retired)
        ));
        assert_eq!(observed.next(), None);
    }

    fn account(server: &str, port: u16, jitter_ms: [u32; 3]) -> PreparedAccount {
        PreparedAccount::copy(AccountRow {
            port_id: [1; 16],
            account_id: [2; 16],
            generation: 1,
            protocol: Protocol::Sip,
            server,
            port,
            username: "desk",
            credential: b"fixture-only",
            jitter_ms,
        })
        .unwrap()
    }

    #[test]
    fn a_dormant_selection_can_be_reversed_without_registering() {
        use std::{io::ErrorKind, net::UdpSocket};

        let registrar = UdpSocket::bind("127.0.0.1:0").unwrap();
        registrar.set_nonblocking(true).unwrap();
        let address = registrar.local_addr().unwrap();
        let provider = |variable, soname| {
            std::env::var_os(variable).map_or_else(|| PathBuf::from(soname), PathBuf::from)
        };
        let host = PhoneHost::new(
            NativePaths {
                sip: provider("RPTADV_SIP_TEST_PROVIDER", "librptadv_sip_adapter.so.2"),
                jitter: provider(
                    "RPTADV_JITTER_TEST_PROVIDER",
                    "librptadv_jitter_adapter.so.1",
                ),
                iax: PathBuf::new(),
                g711: PathBuf::new(),
            },
            Arc::new(|_| panic!("no incoming call is expected")),
        );
        let row = || account("127.0.0.1", address.port(), [20, 40, 100]);
        assert_eq!(host.prepare(vec![row(), row()]), Err(Error::Input));
        let ticket = host.prepare(vec![row()]).unwrap();
        assert_eq!(host.prepare(Vec::new()), Err(Error::Retired));
        assert_eq!(host.stop(), Ok(false));
        assert_eq!(host.drive(ticket, true), Ok(true));
        assert_eq!(host.observe(&[1; 16], &[2; 16], 1), Err(Error::Retired));
        assert_eq!(host.release(ticket), Ok(()));
        assert_eq!(host.release(ticket), Err(Error::Retired));
        assert_eq!(host.stop_within(Duration::from_secs(2)), Ok(true));
        assert_eq!(host.prepare(Vec::new()), Err(Error::Retired));
        assert_eq!(
            registrar.recv(&mut [0; 512]).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    }

    #[test]
    fn a_retained_registrar_keeps_its_resolved_address_on_jitter_change() {
        let id = String::from("account");
        let rows = |server, jitter| {
            BTreeMap::from([(id.clone(), Arc::new(account(server, 5060, jitter)))])
        };
        let original = rows("localhost", [20, 40, 100]);
        let retained = resolve(&original, &BTreeMap::new()).unwrap();
        let address = retained[&id].remote();
        assert!(address.ip().is_loopback());
        assert_eq!(address.port(), 5060);
        let unchanged = resolve(&original, &retained).unwrap();
        assert!(Arc::ptr_eq(&unchanged[&id], &retained[&id]));
        let changed = rows("localhost", [20, 60, 100]);
        let updated = resolve(&changed, &retained).unwrap();
        assert_eq!(updated[&id].remote(), address);
        assert_eq!(updated[&id].account.jitter_ms(), [20, 60, 100]);
        let different = rows("127.0.0.1", [20, 60, 100]);
        assert!(matches!(resolve(&different, &retained), Err(Error::Input)));
        let unspecified = rows("0.0.0.0", [20, 40, 100]);
        assert!(matches!(
            resolve(&unspecified, &BTreeMap::new()),
            Err(Error::Input)
        ));
    }

    #[test]
    fn pending_selection_needs_both_workers_and_exact_registration_receipts() {
        let row = Arc::new(account("127.0.0.1", 5060, [20, 40, 100]));
        let id = row.account_id().to_string();
        let (result, _receipt) = mpsc::sync_channel(1);
        let now = Instant::now();
        let mut plan = PendingSelection {
            started: now,
            rows: BTreeMap::from([(id.clone(), row)]),
            result,
        };
        let mut observed = BTreeMap::from([(id.clone(), (1, 2))]);
        assert_eq!(
            plan.outcome(&observed, true, Ok(()), Ok(true)),
            Some(Ok(()))
        );
        assert_eq!(plan.outcome(&observed, false, Ok(()), Ok(true)), None);
        assert_eq!(plan.outcome(&observed, true, Ok(()), Ok(false)), None);
        assert_eq!(
            plan.outcome(&observed, false, Err(Error::Provider), Ok(true)),
            Some(Err(Error::Provider))
        );
        assert_eq!(
            plan.outcome(&observed, true, Ok(()), Err(&Error::Provider)),
            Some(Err(Error::Provider))
        );
        assert_eq!(plan.outcome(&BTreeMap::new(), true, Ok(()), Ok(true)), None);
        observed.insert(id.clone(), (2, 2));
        assert_eq!(plan.outcome(&observed, true, Ok(()), Ok(true)), None);
        observed.insert(id, (1, 4));
        assert_eq!(
            plan.outcome(&observed, true, Ok(()), Ok(true)),
            Some(Err(Error::Provider))
        );
        plan.started = now - Duration::from_secs(70);
        assert_eq!(
            plan.outcome(&BTreeMap::new(), true, Ok(()), Ok(true)),
            Some(Err(Error::Provider))
        );
    }

    #[test]
    fn failing_one_transport_discards_its_old_observations_without_hiding_the_other() {
        let mut observed = BTreeMap::new();
        let statuses = [1, 1, 2, 3, 0, 4, 3, 0, 4];
        let native: Vec<_> = statuses
            .iter()
            .enumerate()
            .map(|(state, _)| {
                (
                    format!("sip-{state}"),
                    crate::sip_provider::Status {
                        generation: state as u64 + 1,
                        state: state as u32,
                        ..Default::default()
                    },
                )
            })
            .collect();
        let iax = || vec![(String::from("iax"), 12, 2)];
        record_registrations(&mut observed, iax(), Ok(&native));
        for ((id, native), expected) in native.iter().zip(statuses) {
            assert_eq!(observed[id], (native.generation, expected));
        }
        assert_eq!(observed["iax"], (12, 2));

        record_registrations(&mut observed, iax(), Err(&Error::Provider));
        assert_eq!(observed, BTreeMap::from([(String::from("iax"), (12, 2))]));
    }

    #[test]
    fn a_full_handoff_retries_the_same_request_and_cancels_only_its_owner() {
        let (requests, worker) = mpsc::sync_channel(1);
        let attempt = |destination: &str| {
            let (result, receive) = mpsc::sync_channel(1);
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let progress = Arc::new(crate::progress::Progress::default());
            let command = Request::Dial {
                progress: Arc::clone(&progress),
                port: String::from("port"),
                account: String::from("account"),
                generation: 1,
                destination: destination.to_owned(),
                cancel: Arc::clone(&cancel),
                result,
            };
            DialAttempt {
                port: [1; 16],
                account: [2; 16],
                generation: 1,
                requests: requests.clone(),
                command: Some(command),
                result: receive,
                iax: None,
                cancel,
                progress,
            }
        };
        let mut first = attempt("111");
        let mut second = attempt("222");
        assert!(first.advance().unwrap().is_none());
        assert!(second.advance().unwrap().is_none());
        let Request::Dial {
            destination,
            cancel,
            result,
            ..
        } = worker.try_recv().unwrap()
        else {
            panic!("first dial missing")
        };
        assert_eq!(destination, "111");
        assert!(!cancel.load(std::sync::atomic::Ordering::Acquire));
        drop(first);
        assert!(cancel.load(std::sync::atomic::Ordering::Acquire));
        assert!(result.send(DialReply::Final(Err(Error::Retired))).is_err());
        assert!(second.advance().unwrap().is_none());
        let Request::Dial {
            destination,
            cancel,
            result,
            ..
        } = worker.try_recv().unwrap()
        else {
            panic!("second dial missing")
        };
        assert_eq!(destination, "222");
        assert!(!cancel.load(std::sync::atomic::Ordering::Acquire));
        assert!(result.send(DialReply::Final(Err(Error::Provider))).is_ok());
        assert!(matches!(second.advance(), Err(Error::Provider)));
        assert!(matches!(worker.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn a_cancelled_dial_remains_retired_when_the_worker_receives_it() {
        let jitter = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        let paths = NativePaths {
            jitter: jitter.into(),
            sip: PathBuf::new(),
            iax: PathBuf::new(),
            g711: PathBuf::new(),
        };
        let mut worker = Worker::open(
            &paths,
            Arc::new(|_| panic!("an unowned request cannot admit a call")),
        )
        .unwrap();

        for (cancelled, expected) in [(true, Error::Retired), (false, Error::Provider)] {
            let (result, reply) = mpsc::sync_channel(1);
            let request = Request::Dial {
                progress: Arc::new(crate::progress::Progress::default()),
                port: uuid::Uuid::from_bytes([1; 16]).to_string(),
                account: uuid::Uuid::from_bytes([2; 16]).to_string(),
                generation: 1,
                destination: "741".into(),
                cancel: Arc::new(std::sync::atomic::AtomicBool::new(cancelled)),
                result,
            };
            assert!(worker.requests.send(request).is_ok());
            assert!(matches!(
                reply.recv_timeout(Duration::from_secs(2)),
                Ok(DialReply::Final(Err(error))) if error == expected
            ));
        }
        assert_eq!(worker.stop(Duration::from_secs(2)), Ok(true));
    }

    #[test]
    fn an_unconfirmed_iax_selection_cannot_accept_a_queued_dial_or_report_clean_shutdown() {
        let jitter = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        let paths = NativePaths {
            jitter: jitter.into(),
            sip: PathBuf::new(),
            iax: PathBuf::new(),
            g711: PathBuf::new(),
        };
        let mut worker = Worker::open(
            &paths,
            Arc::new(|_| panic!("an unconfirmed account cannot admit a call")),
        )
        .unwrap();
        let row = PreparedAccount::copy(crate::phone::AccountRow {
            port_id: [1; 16],
            account_id: [2; 16],
            generation: 1,
            protocol: Protocol::Iax2,
            server: "127.0.0.1",
            port: 4569,
            username: "test",
            credential: b"fixture-only",
            jitter_ms: [20, 40, 100],
        })
        .unwrap();
        let port = row.port_id().to_string();
        let account = row.account_id().to_string();
        let selection = worker
            .select(BTreeMap::from([(account.clone(), Arc::new(row))]))
            .unwrap()
            .unwrap();
        assert_eq!(
            selection.recv_timeout(Duration::from_secs(2)).unwrap(),
            Err(Error::Provider)
        );

        let (result, reply) = mpsc::sync_channel(1);
        let request = Request::Dial {
            progress: Arc::new(crate::progress::Progress::default()),
            port,
            account,
            generation: 1,
            destination: "741".into(),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            result,
        };
        assert!(worker.requests.send(request).is_ok());
        assert!(matches!(
            reply.recv_timeout(Duration::from_secs(2)),
            Ok(DialReply::Final(Err(Error::Retired)))
        ));
        assert_eq!(worker.stop(Duration::from_secs(2)), Err(Error::Provider));
    }

    // Keep the control owner live while its existing worker requests and receipts are
    // advanced manually. The real registrar tests exercise production worker service.
    fn configured_control_owner() -> (PhoneHost, Receiver<Request>) {
        control_owner_for(Arc::new(account("127.0.0.1", 5060, [20, 40, 100])))
    }

    fn control_owner_for(row: Arc<PreparedAccount>) -> (PhoneHost, Receiver<Request>) {
        let host = PhoneHost::new(
            NativePaths {
                sip: PathBuf::new(),
                iax: PathBuf::new(),
                g711: PathBuf::new(),
                jitter: PathBuf::new(),
            },
            Arc::new(|_| panic!("no incoming call is expected")),
        );
        let key = row.account_id().to_string();
        let generation = row.generation();
        let (requests, pending) = mpsc::sync_channel(1);
        let (_, departed) = mpsc::sync_channel(1);
        {
            let mut state = host.state.lock().unwrap();
            state.selected.insert(key.clone(), row);
            state.worker = Some(Worker {
                requests,
                providers: Providers::default(),
                finished: None,
                departed,
                stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                retired_uncertain: false,
                live_jitter: false,
                observed: Arc::new(Mutex::new(BTreeMap::from([(key, (generation, 2))]))),
            });
        }
        (host, pending)
    }

    // Deliver the exact public dial request to a deterministic selected-account mailbox.
    pub(crate) fn forward_iax_dial(
        row: Arc<PreparedAccount>,
        forward: impl FnOnce(
            String,
            Arc<std::sync::atomic::AtomicBool>,
            SyncSender<DialReply>,
        ) -> crate::iax::DialHandoff,
    ) -> (PhoneHost, DialAttempt) {
        let (host, requests) = control_owner_for(Arc::clone(&row));
        let mut attempt = host
            .begin_dial(
                *row.port_id().as_bytes(),
                *row.account_id().as_bytes(),
                row.generation(),
                "1842",
            )
            .unwrap();
        assert!(attempt.poll(&host).unwrap().is_none());
        let Request::Dial {
            destination,
            cancel,
            result,
            ..
        } = requests.try_recv().unwrap()
        else {
            panic!("expected the selected account's dial request");
        };
        let handoff = forward(destination, cancel, result.clone());
        assert!(result.try_send(DialReply::Iax(handoff)).is_ok());
        assert!(attempt.poll(&host).unwrap().is_none());
        (host, attempt)
    }

    pub(crate) fn configured_account_status(status: u32) -> PhoneHost {
        let (host, _) = configured_control_owner();
        {
            let state = host.state.lock().unwrap();
            let mut observed = state.worker.as_ref().unwrap().observed.lock().unwrap();
            observed.values_mut().next().unwrap().1 = status;
        }
        host
    }

    #[test]
    fn a_provider_without_live_jitter_retains_the_running_selection() {
        let (host, requests) = configured_control_owner();
        let changed = account("127.0.0.1", 5060, [20, 60, 100]);
        assert_eq!(host.prepare(vec![changed]), Err(Error::Provider));
        assert_eq!(host.observe(&[1; 16], &[2; 16], 1), Ok(2));
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        let state = host.state.lock().unwrap();
        assert!(state.ticket.is_none());
        assert_eq!(
            state.selected.values().next().unwrap().jitter_ms(),
            [20, 40, 100]
        );
    }

    #[test]
    fn a_pending_dial_cannot_enter_the_worker_after_registration_readiness_changes() {
        let (host, requests) = configured_control_owner();
        let mut dial = host.begin_dial([1; 16], [2; 16], 1, "222").unwrap();
        {
            let state = host.state.lock().unwrap();
            let mut observed = state.worker.as_ref().unwrap().observed.lock().unwrap();
            observed.values_mut().next().unwrap().1 = 1;
        }
        assert!(matches!(dial.poll(&host), Err(Error::Retired)));
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn an_unconfirmed_worker_shutdown_retains_its_failure_after_join() {
        let (host, _requests) = configured_control_owner();
        let mut state = host.state.lock().unwrap();
        let owner = state.worker.as_mut().unwrap();
        let (finish, release) = mpsc::channel();
        let (departure, departed) = mpsc::channel();
        owner.departed = departed;
        owner.finished = Some(thread::spawn(move || {
            let _departure = departure;
            release.recv().map_err(|_| Error::Provider)?;
            Err(Error::Provider)
        }));
        assert_eq!(owner.stop(Duration::ZERO), Ok(false));
        assert_eq!(owner.stop(Duration::from_millis(1)), Ok(false));
        finish.send(()).unwrap();
        assert_eq!(owner.stop(Duration::from_secs(2)), Err(Error::Provider));
        assert!(owner.finished.is_none());
        assert_eq!(owner.stop(Duration::ZERO), Err(Error::Provider));
    }

    #[test]
    fn a_legacy_iax_executor_rejects_unsupported_buffer_policies_before_publication() {
        use std::path::Path;

        let (host, requests) = configured_control_owner();
        let mut client = crate::iax::IaxClient::open(
            Path::new("librptadviax2.so.2"),
            Path::new("librptadv_codec_g711.so.1"),
        )
        .unwrap();
        client.use_legacy_executor_for_test();
        let row = |jitter_ms| crate::calls::echo_account_generation(4569, 1, jitter_ms);
        let initial = Arc::new(row([20, 40, 100]));
        let alternative = row([10, 20, 40]);
        let id = initial.account_id().to_string();
        {
            let mut state = host.state.lock().unwrap();
            state.selected.clear();
            let owner = state.worker.as_mut().unwrap();
            owner.live_jitter = true;
            owner.providers.iax = Some(client);
            *owner.observed.lock().unwrap() = BTreeMap::from([(id.clone(), (1, 2))]);
        }
        // First installation rejects a buffer profile the older executor cannot create.
        assert_eq!(host.prepare(vec![alternative]), Err(Error::Provider));
        {
            host.state
                .lock()
                .unwrap()
                .selected
                .insert(id, Arc::clone(&initial));
        }
        // An installed account also cannot apply an unsupported live policy change.
        assert_eq!(host.prepare(vec![row([10, 20, 40])]), Err(Error::Provider));
        let accepted = host.prepare(vec![row([20, 40, 100])]).unwrap();
        assert_eq!(host.release(accepted), Ok(()));
        assert_eq!(
            host.observe(
                initial.port_id().as_bytes(),
                initial.account_id().as_bytes(),
                1
            ),
            Ok(2)
        );
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn pending_configuration_withdrawal_survives_pressure_and_keeps_its_owner_on_failure() {
        let (host, requests) = configured_control_owner();
        assert_eq!(host.stop(), Ok(false));
        let mut dial = host.begin_dial([1; 16], [2; 16], 1, "222").unwrap();
        assert!(dial.poll(&host).unwrap().is_none());
        let withdraw = host.prepare(Vec::new()).unwrap();
        assert_eq!(host.drive(withdraw, false), Ok(false));
        let Request::Dial {
            destination,
            result,
            ..
        } = requests.try_recv().unwrap()
        else {
            panic!("the queued dial must stay first")
        };
        assert_eq!(destination, "222");
        drop(result);
        assert!(matches!(dial.poll(&host), Err(Error::Provider)));
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));

        assert_eq!(host.drive(withdraw, false), Ok(false));
        let Request::Select { rows, result, .. } = requests.try_recv().unwrap() else {
            panic!("expected withdrawal after mailbox capacity returns")
        };
        assert!(rows.is_empty());
        assert_eq!(host.drive(withdraw, true), Ok(false));
        assert_eq!(host.release(withdraw), Err(Error::Provider));
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        {
            let mut state = host.state.lock().unwrap();
            let Phase::Applying(waiting) = &mut state.ticket.as_mut().unwrap().phase else {
                panic!("the withdrawal must still be in flight");
            };
            waiting.submitted = Instant::now() - Duration::from_secs(75);
        }
        assert_eq!(host.drive(withdraw, true), Err(Error::Provider));
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        assert_eq!(host.observe(&[1; 16], &[2; 16], 1), Ok(2));

        drop(result);
        assert_eq!(host.drive(withdraw, true), Ok(false));
        let Request::Select { rows, result, .. } = requests.try_recv().unwrap() else {
            panic!("expected reversal to restore the prior selection")
        };
        let id = uuid::Uuid::from_bytes([2; 16]).to_string();
        assert_eq!(rows.len(), 1);
        assert!(Arc::ptr_eq(
            &rows[&id],
            &host.state.lock().unwrap().selected[&id]
        ));
        result.send(Err(Error::Provider)).unwrap();
        assert_eq!(host.drive(withdraw, true), Err(Error::Provider));
        assert_eq!(host.release(withdraw), Err(Error::Provider));
        assert_eq!(host.stop(), Ok(false));
        assert_eq!(host.observe(&[1; 16], &[2; 16], 1), Ok(2));
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn disconnected_configuration_owner_leaves_an_unsubmitted_plan_reversible() {
        let (host, requests) = configured_control_owner();
        let withdraw = host.prepare(Vec::new()).unwrap();
        let mut dial = host.begin_dial([1; 16], [2; 16], 1, "222").unwrap();
        drop(requests);
        assert!(matches!(dial.poll(&host), Err(Error::Provider)));
        assert_eq!(host.drive(withdraw, false), Err(Error::Provider));
        assert_eq!(host.drive(withdraw, true), Ok(true));
        assert_eq!(host.drive(withdraw, false), Err(Error::Provider));
        assert_eq!(host.release(withdraw), Ok(()));
        assert_eq!(host.observe(&[1; 16], &[2; 16], 1), Ok(2));
        assert_eq!(host.stop(), Ok(false));
    }
}

//! One bounded private account worker and the exact native transition it owns.
mod gateway;
use crate::{
    Error,
    calls::PrivateCall,
    phone::{PreparedAccount, Protocol},
};
#[cfg(feature = "native-fixtures")]
use crate::{JitterProvider, accounts::Route, calls::SipPhones, sip_provider::Provider};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
#[cfg(feature = "native-fixtures")]
use std::{
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    path::{Path, PathBuf},
};

/// Private adapter paths selected by the frontend's existing installed-provider owner.
#[cfg(feature = "native-fixtures")]
pub struct NativePaths {
    pub sip: PathBuf,
    pub jitter: PathBuf,
    pub iax: PathBuf,
    pub g711: PathBuf,
}

#[cfg(feature = "native-fixtures")]
impl NativePaths {
    /// Resolve the private jitter adapter and the system SIP, IAX and G.711
    /// versioned loader names. Selecting paths opens no providers.
    pub fn installed(directory: &Path) -> Self {
        Self {
            sip: "librptadv_sip_adapter.so.2".into(),
            jitter: directory.join(rptadv_jitter_client::JITTER_LIBRARY_NAME),
            #[cfg(feature = "native-fixtures")]
            iax: "librptadviax2.so.2".into(),
            g711: "librptadv_codec_g711.so.1".into(),
        }
    }
}

#[derive(Default, Clone)]
#[cfg(feature = "native-fixtures")]
struct Providers {
    sip: Option<Arc<Provider>>,
    #[cfg(feature = "native-fixtures")]
    iax: Option<crate::iax::IaxClient>,
}
#[cfg(feature = "native-fixtures")]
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
    #[cfg(feature = "native-fixtures")]
    Iax(crate::iax::DialHandoff),
}

enum Request {
    Select {
        rows: Rows,
        #[cfg(feature = "native-fixtures")]
        providers: Providers,
        result: SyncSender<Result<(), Error>>,
    },
    Dial {
        lease: uuid::Uuid,
        port: String,
        account: String,
        generation: u64,
        destination: String,
        progress: Arc<crate::progress::Progress>,
        cancel: Arc<std::sync::atomic::AtomicBool>,
        result: SyncSender<DialReply>,
    },
}
#[cfg(feature = "native-fixtures")]
struct PendingSelection {
    started: Instant,
    rows: Rows,
    result: SyncSender<Result<(), Error>>,
}

#[cfg(feature = "native-fixtures")]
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

#[cfg(feature = "native-fixtures")]
struct PendingDial {
    native: crate::calls::Outgoing,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    result: SyncSender<DialReply>,
}
/// One frontend-owned request. A full worker mailbox leaves its exact command here.
pub struct DialAttempt {
    pub(crate) progress: Arc<crate::progress::Progress>,
    lease: uuid::Uuid,
    port: [u8; 16],
    account: [u8; 16],
    generation: u64,
    requests: SyncSender<Request>,
    command: Option<Request>,
    result: Receiver<DialReply>,
    #[cfg(feature = "native-fixtures")]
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
        #[cfg(feature = "native-fixtures")]
        if let Some(handoff) = &mut self.iax {
            if !handoff.submit()? {
                return Ok(None);
            }
            self.iax = None;
        }
        match self.result.try_recv() {
            Ok(DialReply::Final(result)) => result.map(Some),
            #[cfg(feature = "native-fixtures")]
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
        let lease = self.lease;
        self.poll_with_readiness(|| {
            let state = host.observe(&port, &account, generation)?;
            if host.lease(&account)? != lease {
                return Err(Error::Retired);
            }
            Ok(state)
        })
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

type Observed = Arc<Mutex<BTreeMap<String, (u64, u32)>>>;

struct Worker {
    requests: SyncSender<Request>,
    #[cfg(feature = "native-fixtures")]
    providers: Providers,
    finished: Option<JoinHandle<Result<(), Error>>>,
    departed: Receiver<()>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    retired_uncertain: bool,
    #[cfg(feature = "native-fixtures")]
    live_jitter: bool,
    observed: Observed,
}

#[cfg(feature = "native-fixtures")]
fn record_registrations(
    observed: &mut BTreeMap<String, (u64, u32)>,
    #[cfg(feature = "native-fixtures")] iax: Vec<(String, u64, u32)>,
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

#[cfg(all(test, feature = "native-fixtures"))]
thread_local! {
    static REFUSE_WORKER_START: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Worker {
    #[cfg(feature = "native-fixtures")]
    fn open(paths: &NativePaths, incoming: Incoming) -> Result<Self, Error> {
        let jitter = unsafe { JitterProvider::load(&paths.jitter) }?;
        let mut worker = Self::start({
            let jitter = Arc::clone(&jitter);
            move |receiver, halted, snapshot| {
                Self::serve_native(jitter, incoming, receiver, halted, snapshot)
            }
        })?;
        worker.live_jitter = jitter.live_update;
        Ok(worker)
    }

    #[cfg(feature = "native-fixtures")]
    fn serve_native(
        jitter: Arc<JitterProvider>,
        incoming: Incoming,
        receiver: Receiver<Request>,
        halted: Arc<std::sync::atomic::AtomicBool>,
        snapshot: Observed,
    ) -> Result<(), Error> {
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
                    ..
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
    }

    fn start(
        serve: impl FnOnce(
            Receiver<Request>,
            Arc<std::sync::atomic::AtomicBool>,
            Observed,
        ) -> Result<(), Error>
        + Send
        + 'static,
    ) -> Result<Self, Error> {
        #[cfg(all(test, feature = "native-fixtures"))]
        if REFUSE_WORKER_START.replace(false) {
            return Err(Error::Provider);
        }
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
                serve(receiver, halted, snapshot)
            })
            .map_err(|_| Error::Provider)?;
        Ok(Self {
            requests,
            #[cfg(feature = "native-fixtures")]
            live_jitter: false,
            #[cfg(feature = "native-fixtures")]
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
            #[cfg(feature = "native-fixtures")]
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

#[cfg(feature = "native-fixtures")]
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

// The native owner resolves its provider before moving to the worker. The
// gateway owner never loads a local provider.
enum Owner {
    #[cfg(feature = "native-fixtures")]
    Native(NativePaths, Incoming),
    Gateway(gateway::Endpoint),
}

/// Per-frontend participant. A ticket identity is a checked opaque integer and is never dereferenced.
pub struct PhoneHost {
    owner: Owner,
    state: Mutex<State>,
}
impl Drop for PhoneHost {
    fn drop(&mut self) {
        // A pending dial holds a mailbox sender, never lifetime authority.
        if self.endpoint().is_some()
            && let Some(worker) = &self
                .state
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .worker
        {
            worker
                .stop
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }
}
impl PhoneHost {
    fn endpoint(&self) -> Option<&gateway::Endpoint> {
        match &self.owner {
            Owner::Gateway(endpoint) => Some(endpoint),
            #[cfg(feature = "native-fixtures")]
            Owner::Native(..) => None,
        }
    }
    fn lease(&self, account: &[u8; 16]) -> Result<uuid::Uuid, Error> {
        match &self.owner {
            Owner::Gateway(endpoint) => {
                endpoint.lease_for(&uuid::Uuid::from_bytes(*account).to_string())
            }
            #[cfg(feature = "native-fixtures")]
            Owner::Native(..) => Ok(uuid::Uuid::nil()),
        }
    }
    /// Inert until a complete native private selection is prepared.
    #[cfg(feature = "native-fixtures")]
    pub fn new(paths: NativePaths, incoming: Incoming) -> Self {
        Self::with_owner(Owner::Native(paths, incoming))
    }

    /// Standalone registration trial only. Never fall back to a second owner.
    /// Standalone uses one authenticated gateway worker for each authorized account.
    pub fn external(incoming: Incoming) -> Self {
        Self::trial_gateway(gateway::Trial::Bidirectional(incoming))
    }

    pub fn registration_gateway() -> Self {
        Self::trial_gateway(gateway::Trial::Registration)
    }

    /// Single outbound SIP trial, using the same authenticated station listener.
    pub fn outbound_gateway() -> Self {
        Self::trial_gateway(gateway::Trial::Outbound(Protocol::Sip))
    }

    /// Keep distinct SIP attempts on the selected registration.
    pub fn concurrent_sip_gateway() -> Self {
        Self::trial_gateway(gateway::Trial::ConcurrentSip)
    }

    /// Single outbound IAX2 trial, with scheduled receive credit.
    pub fn outbound_iax_gateway() -> Self {
        Self::trial_gateway(gateway::Trial::Outbound(Protocol::Iax2))
    }

    /// Single incoming trial. Product retains both admission decisions.
    pub fn incoming_gateway(protocol: Protocol, incoming: Incoming) -> Self {
        Self::trial_gateway(gateway::Trial::Incoming(protocol, incoming))
    }

    /// Two independent SIP dialogs on one registration, both admitted by Product.
    pub fn incoming_sip_pair_gateway(incoming: Incoming) -> Self {
        Self::trial_gateway(gateway::Trial::IncomingSipPair(incoming))
    }

    fn trial_gateway(trial: gateway::Trial) -> Self {
        let mut endpoint = gateway::Endpoint::systemd();
        endpoint.trial = trial;
        Self::with_owner(Owner::Gateway(endpoint))
    }

    fn with_owner(owner: Owner) -> Self {
        Self {
            owner,
            state: Mutex::new(State {
                worker: None,
                ticket: None,
                selected: Rows::new(),
                stopping: false,
            }),
        }
    }
    fn supports_policy(&self, _worker: &Worker, _protocol: Protocol) -> bool {
        match &self.owner {
            Owner::Gateway(endpoint) => matches!(endpoint.trial, gateway::Trial::Bidirectional(_)),
            #[cfg(feature = "native-fixtures")]
            Owner::Native(..) => {
                _worker.live_jitter
                    && (_protocol != Protocol::Iax2
                        || _worker
                            .providers
                            .iax
                            .as_ref()
                            .is_some_and(|client| client.supports_live_policy()))
            }
        }
    }
    /// Copy checks are complete before allocating a new native owner. No registration starts here.
    pub fn prepare(&self, rows: Vec<PreparedAccount>) -> Result<usize, Error> {
        static LAST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let mut state = self.state.lock().map_err(|_| Error::Provider)?;
        if state.stopping || state.ticket.is_some() {
            return Err(Error::Retired);
        }
        if let Some(endpoint) = self.endpoint()
            && ((rows.len() > 1 && !matches!(endpoint.trial, gateway::Trial::Bidirectional(_)))
                || rows
                    .iter()
                    .any(|row| !endpoint.trial.accepts(row.protocol())))
        {
            return Err(Error::Input);
        }
        if self.endpoint().is_some() && !rows.is_empty() {
            crate::gateway_pcm::provider().map_err(|_| Error::Provider)?;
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
                    if !self.supports_policy(
                        state.worker.as_ref().ok_or(Error::Retired)?,
                        record.protocol(),
                    ) {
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
        if state.worker.is_none() {
            state.worker = Some(match &self.owner {
                #[cfg(feature = "native-fixtures")]
                Owner::Native(paths, incoming) => Worker::open(paths, Arc::clone(incoming))?,
                Owner::Gateway(endpoint) => {
                    let endpoint = endpoint.clone();
                    Worker::start(move |rx, stop, observed| endpoint.serve(rx, stop, observed))?
                }
            });
        }
        #[cfg(feature = "native-fixtures")]
        if let Owner::Native(paths, _) = &self.owner {
            state
                .worker
                .as_mut()
                .expect("started")
                .providers
                .require(paths, &next)?;
        }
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
        let lease = self.lease(&account)?;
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
        let progress = Arc::new(crate::progress::Progress::gateway());
        let command = Request::Dial {
            lease,
            progress: Arc::clone(&progress),
            port: uuid::Uuid::from_bytes(port).to_string(),
            account: uuid::Uuid::from_bytes(account).to_string(),
            generation,
            destination: destination.to_owned(),
            cancel: Arc::clone(&cancel),
            result,
        };
        Ok(DialAttempt {
            lease,
            port,
            account,
            generation,
            requests,
            command: Some(command),
            result: receiver,
            #[cfg(feature = "native-fixtures")]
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

#[cfg(all(test, feature = "native-fixtures"))]
pub(crate) mod dial_tests;

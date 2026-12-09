use crate::accounts::Route as PreparedAccount;
use crate::sip_provider::{Account, Provider, Status};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fmt,
    rc::Rc,
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::sync::mpsc as mailbox;

#[path = "registration_calls.rs"]
pub(crate) mod calls;

pub(crate) const SERVICE_INTERVAL: Duration = Duration::from_millis(10);
// Native shutdown has a documented 30-second bound; allow scheduling headroom.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(35);
type Reply<T> = mpsc::SyncSender<Result<T, Error>>;
type Owner = Rc<RefCell<Entry>>;

/// Redacted startup, publication or cleanup failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Provider(crate::sip_provider::Error),
    Owner,
    Shutdown,
    Call,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider(error) => error.fmt(f),
            Self::Call => f.write_str("SIP call is unavailable"),
            Self::Owner => f.write_str("SIP registration owner is unavailable"),
            Self::Shutdown => f.write_str("SIP shutdown did not quiesce; provider lease retained"),
        }
    }
}
impl From<crate::sip_provider::Error> for Error {
    fn from(error: crate::sip_provider::Error) -> Self {
        Self::Provider(error)
    }
}

enum Command {
    Apply(Vec<Arc<PreparedAccount>>, Reply<()>),
    Observe(Reply<(bool, Vec<(String, Status)>)>),
    Stop,
    Call(calls::Command),
}

/// Composition-owned reactor; no account owns an OS thread or a runtime.
pub(crate) struct Worker {
    sender: mailbox::Sender<Command>,
    thread: Option<JoinHandle<Result<(), Error>>>,
    // Retain code beyond join, including Rust thread-local cleanup in the host.
    _provider: Arc<Provider>,
    _catalog: Arc<rptadv_codec_client::CodecCatalog>,
    stop_failed: bool,
    incoming: mpsc::Receiver<calls::Receipt>,
    client: calls::Client,
}

fn finish_worker_startup(
    ready: mpsc::Receiver<Result<(), Error>>,
    thread: JoinHandle<Result<(), Error>>,
) -> Result<JoinHandle<Result<(), Error>>, Error> {
    match ready.recv().unwrap_or(Err(Error::Owner)) {
        Ok(()) => Ok(thread),
        Err(error) => {
            let _ = thread.join();
            Err(error)
        }
    }
}

impl Worker {
    pub(crate) fn from_provider(provider: Arc<Provider>) -> Result<Self, Error> {
        let catalog = Arc::new(super::codec::load_catalog().map_err(|_| Error::Owner)?);
        let (sender, receiver) = mailbox::channel(1);
        let calls = calls::Client::new(sender.clone());
        let client = calls.clone();
        let (incoming, receipts) = mpsc::sync_channel(8);
        let owned = Arc::clone(&provider);
        let owned_catalog = Arc::clone(&catalog);
        let (ready, started) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("rpt-sip-accounts".into())
            .spawn(move || {
                let _ = calls.owner.set(std::thread::current().id());
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .max_blocking_threads(1)
                    .build()
                    .map_err(|_| Error::Owner);
                let _ = ready.send(runtime.as_ref().map(|_| ()).map_err(|error| *error));
                let runtime = runtime?;
                let result = runtime
                    .block_on(Reactor::new(owned, calls, incoming, owned_catalog).run(receiver));
                // Network resolution belongs to the frontend's bounded route owner.
                drop(runtime);
                result
            })
            .map_err(|_| Error::Owner)?;
        let thread = finish_worker_startup(started, thread)?;
        Ok(Self {
            sender,
            thread: Some(thread),
            _provider: provider,
            _catalog: catalog,
            stop_failed: false,
            incoming: receipts,
            client,
        })
    }
    /// Clone only the existing serial reactor's checked command sender.
    pub(crate) fn client(&self) -> calls::Client {
        self.client.clone()
    }

    /// Drain bounded signaling receipts on foreground, outside the callback owner.
    pub(crate) fn incoming(&self) -> Option<calls::Receipt> {
        self.incoming.try_recv().ok()
    }
    fn request<T>(&self, command: impl FnOnce(Reply<T>) -> Command) -> Result<T, Error> {
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .blocking_send(command(reply))
            .map_err(|_| Error::Owner)?;
        result.recv().map_err(|_| Error::Owner)?
    }
    /// Run only on adoption. Dormant product configuration owns immutable
    /// rows; allocating native Sofia contexts belongs to this reactor alone.
    pub(crate) fn apply(&self, accounts: Vec<Arc<PreparedAccount>>) -> Result<(), Error> {
        self.request(|reply| Command::Apply(accounts, reply))
    }
    pub(crate) fn observe(&self) -> Result<(bool, Vec<(String, Status)>), Error> {
        self.request(Command::Observe)
    }
    /// Request removal, service shutdown, then join before releasing the code lease.
    pub(crate) fn stop(&mut self) -> Result<(), Error> {
        if self.stop_failed {
            return Err(Error::Shutdown);
        }
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        let _ = self.sender.blocking_send(Command::Stop);
        let result = thread.join().map_err(|_| Error::Owner).and_then(|r| r);
        self.stop_failed = result.is_err();
        result
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            eprintln!("{error}");
        }
    }
}

struct Candidate {
    retained: Vec<(Owner, [u32; 3], [u32; 3])>,
    accounts: BTreeMap<String, Owner>,
    added: Vec<Owner>,
    removed: Vec<Owner>,
}
struct Reactor {
    catalog: Arc<rptadv_codec_client::CodecCatalog>,
    provider: Arc<Provider>,
    active: BTreeMap<String, Owner>,
    retiring: Vec<Owner>,
    activating: Vec<Owner>,
    selection_failed: bool,
    failed: bool,
    calls: calls::Client,
    incoming: mpsc::SyncSender<calls::Receipt>,
    last_incoming_account: String,
    continuing_calls: bool,
}
impl Reactor {
    fn new(
        provider: Arc<Provider>,
        calls: calls::Client,
        incoming: mpsc::SyncSender<calls::Receipt>,
        catalog: Arc<rptadv_codec_client::CodecCatalog>,
    ) -> Self {
        Self {
            catalog,
            provider,
            active: BTreeMap::new(),
            retiring: Vec::new(),
            activating: Vec::new(),
            selection_failed: false,
            failed: false,
            calls,
            incoming,
            last_incoming_account: String::new(),
            continuing_calls: false,
        }
    }
    fn prepare(&mut self, accounts: Vec<Arc<PreparedAccount>>) -> Result<Candidate, Error> {
        // Reserve both commit and abort retirement before product publication.
        self.retiring.reserve(self.active.len() + accounts.len());
        let mut candidate = Candidate {
            retained: Vec::new(),
            accounts: BTreeMap::new(),
            added: Vec::with_capacity(accounts.len()),
            removed: Vec::with_capacity(self.active.len()),
        };
        for account in accounts {
            let id = account.account.account_id().to_string();
            let retained = self
                .active
                .get(&id)
                .filter(|entry| entry.borrow().settings.generation() == account.generation());
            let entry = if let Some(entry) = retained {
                candidate.retained.push((
                    Rc::clone(entry),
                    entry.borrow().delays_ms,
                    account.account.jitter_ms(),
                ));
                Rc::clone(entry)
            } else {
                match Entry::new(&self.provider, account) {
                    Ok(entry) => {
                        let entry = Rc::new(RefCell::new(entry));
                        candidate.added.push(Rc::clone(&entry));
                        entry
                    }
                    Err(error) => {
                        self.retire(candidate.added);
                        return Err(error);
                    }
                }
            };
            candidate.accounts.insert(id, entry);
        }
        for (id, old) in &self.active {
            if !candidate
                .accounts
                .get(id)
                .is_some_and(|new| Rc::ptr_eq(old, new))
            {
                candidate.removed.push(Rc::clone(old));
            }
        }
        Ok(candidate)
    }
    fn retire(&mut self, entries: Vec<Owner>) {
        let now = Instant::now();
        for entry in entries {
            entry.borrow_mut().retire(now);
            self.retiring.push(entry);
        }
    }
    fn apply(&mut self, accounts: Vec<Arc<PreparedAccount>>) -> Result<(), Error> {
        let candidate = self.prepare(accounts)?;
        for (index, (entry, _, delays_ms)) in candidate.retained.iter().enumerate() {
            let result = entry.borrow_mut().set_delays(*delays_ms);
            if let Err(error) = result {
                // Restore every touched slot before the reactor services any callback.
                // The product can retry the old selection if this restoration also fails.
                let mut restore = Ok(());
                for (touched, old, _) in candidate.retained[..=index].iter().rev() {
                    restore = touched.borrow_mut().set_delays(*old).and(restore);
                }
                self.retire(candidate.added);
                return restore.and(Err(error));
            }
        }
        self.active = candidate.accounts;
        self.retire(candidate.removed);
        self.selection_failed = false;
        // A retained account may still be waiting for an earlier registration to retire.
        self.activating.retain(|entry| !entry.borrow().retiring);
        self.activating.extend(candidate.added);
        Ok(())
    }
    async fn service(&mut self) {
        let now = Instant::now();
        for entry in self.active.values().chain(self.retiring.iter()) {
            let mut entry = entry.borrow_mut();
            if !entry.done {
                entry.service(now);
                if entry.done {
                    // Every retained call gets its final service pass, including earlier batches.
                    entry.batch_cursor = 0;
                }
            }
        }
        // A late withdrawal for the same registrar identity can remove a new
        // binding. Wait for the actual old account retirement before activation.
        if self.retiring.is_empty() && !self.failed {
            for entry in std::mem::take(&mut self.activating) {
                if entry.borrow_mut().activate(now).is_err() {
                    self.selection_failed = true;
                }
            }
        }
        let restart = !self.continuing_calls;
        self.continuing_calls = false;
        for owner in self.active.values().chain(&self.retiring) {
            self.continuing_calls |= owner.borrow_mut().next_call_batch(restart);
        }
        self.service_outgoing().await;
        self.service_calls();
        self.retiring.retain(|entry| {
            let mut entry = entry.borrow_mut();
            self.failed |= entry.abandoned;
            let finished = entry.done && entry.batch_cursor >= entry.batch_through;
            if finished {
                // The last product callbacks have returned on this serial reactor.
                entry.stop_callbacks();
            }
            !finished
        });
        if self.continuing_calls {
            // Return to the command/timer select before servicing the next group.
            self.calls.wake.notify_one();
        }
    }
    async fn run(mut self, mut receiver: mailbox::Receiver<Command>) -> Result<(), Error> {
        let mut ticker = tokio::time::interval(SERVICE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut stopping = false;
        let wake = Arc::clone(&self.calls.wake);
        loop {
            // A queued continuation already makes service runnable. The next batch checks
            // its own deadlines; scan all calls for a sleep deadline only between sweeps.
            let deadline = if self.continuing_calls {
                None
            } else {
                self.earliest_call_deadline()
            };
            let due = async {
                if let Some(at) = deadline {
                    tokio::time::sleep_until(at.into()).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                _ = due => self.service().await,
                _ = ticker.tick() => self.service().await,
                _ = wake.notified() => self.service().await,
                command = receiver.recv(), if !stopping => match command {
                    Some(Command::Apply(accounts, reply)) => { let _ = reply.send(self.apply(accounts)); }
                    Some(Command::Observe(reply)) => {
                        let state = if self.failed { Err(Error::Shutdown) } else if self.selection_failed { Err(Error::Call) } else {
                            Ok((self.activating.is_empty() && self.retiring.is_empty(),
                                self.active.iter().map(|(id, owner)| (id.clone(), owner.borrow().last)).collect()))
                        };
                        let _ = reply.send(state);
                    }
                    Some(Command::Call(command)) => self.call_command(command).await,
                    Some(Command::Stop) | None => {
                        for entry in self.active.values().chain(&self.retiring) { entry.borrow_mut().stop_callbacks(); }
                        stopping = true;
                        receiver.close();
                        let entries = std::mem::take(&mut self.active).into_values().collect();
                        self.activating.clear();
                        self.retire(entries);
                    }
                }
            }
            if stopping && self.retiring.is_empty() {
                return if self.failed {
                    Err(Error::Shutdown)
                } else {
                    Ok(())
                };
            }
        }
    }
}

struct Entry {
    account: Account,
    settings: Arc<PreparedAccount>,
    delays_ms: [u32; 3],
    last: Status,
    authentication: Option<Instant>,
    binding: Option<Instant>,
    shutdown: Option<Instant>,
    retiring: bool,
    done: bool,
    abandoned: bool,
    calls: BTreeMap<u64, calls::Slot>,
    call_batch: [u64; calls::SERVICE_BATCH],
    batch_cursor: u64,
    batch_through: u64,
}
impl Entry {
    fn new(provider: &Arc<Provider>, settings: Arc<PreparedAccount>) -> Result<Self, Error> {
        let account = settings.account.open_sip(provider, settings.remote)?;
        let last = account.status()?;
        Ok(Self {
            account,
            delays_ms: settings.account.jitter_ms(),
            settings,
            last,
            authentication: None,
            binding: None,
            shutdown: None,
            retiring: false,
            done: false,
            abandoned: false,
            calls: calls::empty(),
            call_batch: [0; calls::SERVICE_BATCH],
            batch_cursor: 0,
            batch_through: 0,
        })
    }
    fn set_delays(&mut self, delays_ms: [u32; 3]) -> Result<(), Error> {
        // The same pass also restores any partially applied selection on rollback.
        for slot in self.calls.values() {
            slot.set_delays(delays_ms)?;
        }
        self.delays_ms = delays_ms;
        Ok(())
    }
    fn auth_deadline(&self, now: Instant) -> Instant {
        now + Duration::from_secs(30)
    }
    fn activate(&mut self, now: Instant) -> Result<(), Error> {
        if let Err(error) = self.account.activate() {
            self.begin_shutdown(now);
            return Err(error.into());
        }
        self.authentication = Some(self.auth_deadline(now));
        self.last = self.account.status()?;
        Ok(())
    }
    fn begin_shutdown(&mut self, now: Instant) {
        if self.shutdown.is_some() || self.done {
            return;
        }
        self.retire_calls();
        self.authentication = None;
        self.binding = None;
        if self.account.shutdown().is_err() {
            self.abandon();
        } else {
            self.shutdown = Some(now + SHUTDOWN_LIMIT);
        }
    }
    fn abandon(&mut self) {
        self.done = true;
        self.abandoned = true;
        eprintln!(
            "phone account {}: SIP shutdown did not quiesce; retaining provider",
            self.settings.account.account_id()
        );
    }
    fn retire(&mut self, now: Instant) {
        if self.retiring || self.done {
            return;
        }
        self.retiring = true;
        self.retire_calls();
        if matches!(self.last.state, 1 | 2) && self.account.unregister().is_ok() {
            self.authentication = Some(self.auth_deadline(now));
        } else {
            self.begin_shutdown(now);
        }
    }
    fn expired(&mut self, now: Instant) -> bool {
        if self.done {
            return true;
        }
        if self.shutdown.is_some_and(|deadline| now >= deadline) {
            self.abandon();
            return true;
        }
        if self.authentication.is_some_and(|deadline| now >= deadline)
            || self.binding.is_some_and(|deadline| now >= deadline)
        {
            eprintln!(
                "phone account {}: SIP authentication or registration lifetime expired",
                self.settings.account.account_id()
            );
            self.begin_shutdown(now);
            return true;
        }
        false
    }
    fn record_status(&mut self, status: Status, now: Instant) {
        if status.state != self.last.state || status.sip_status != self.last.sip_status {
            eprintln!(
                "phone account {}: SIP state {} response {}",
                self.settings.account.account_id(),
                status.state,
                status.sip_status
            );
        }
        // A reauthentication challenge preserves the old accepted binding deadline.
        // Silent automatic refresh uses the native transaction timer, never a fabricated start event.
        if status.state == 2
            && (status.registrations != self.last.registrations
                || status.sequence != self.last.sequence)
        {
            self.binding = Some(now + Duration::from_secs(u64::from(status.accepted_expires)));
        }
        self.last = status;
    }

    fn fail_service_turn(&mut self, error: Error, now: Instant) {
        eprintln!(
            "phone account {}: {error}",
            self.settings.account.account_id()
        );
        self.begin_shutdown(now);
    }

    fn service(&mut self, now: Instant) {
        self.service_with_clock(now, &mut Instant::now);
    }

    fn service_with_clock(&mut self, now: Instant, read_clock: &mut dyn FnMut() -> Instant) {
        let now = now.max(read_clock());
        // Check existing deadlines before native work or a queued success can renew them.
        if self.expired(now) {
            return;
        }
        let observed = self.account.service().and_then(|()| self.account.status());
        self.finish_service_turn(observed, now, read_clock);
    }

    fn finish_service_turn(
        &mut self,
        observed: Result<Status, crate::sip_provider::Error>,
        now: Instant,
        read_clock: &mut dyn FnMut() -> Instant,
    ) {
        let status = match observed {
            Ok(status) => status,
            Err(error) => {
                self.fail_service_turn(error.into(), now);
                return;
            }
        };
        let now = now.max(read_clock());
        if !matches!(status.state, 7 | 8) && self.expired(now) {
            return;
        }
        self.record_status(status, now);
        if let Err(error) = self.collect_calls() {
            self.fail_service_turn(error, now);
        }
        match status.state {
            7 if self.account.destroy().is_ok() => self.done = true,
            7 | 8 => self.abandon(),
            5 => self.begin_shutdown(now),
            4 if self.retiring => self.begin_shutdown(now),
            1 if self.authentication.is_none() => {
                self.authentication = Some(self.auth_deadline(now))
            }
            2 if !self.retiring => self.authentication = None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, SHUTDOWN_LIMIT};
    use crate::{
        sip::route_tests::{provider, route, socket, wait_for},
        test_sip_registrar as registrar,
    };
    use std::{
        io::ErrorKind,
        net::{SocketAddr, UdpSocket},
        time::{Duration, Instant},
    };

    fn receive_pending(socket: &UdpSocket, wire: &mut [u8]) -> Option<(String, SocketAddr)> {
        match registrar::receive_register(socket, wire) {
            Ok(packet) => Some(packet),
            Err(error) if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                None
            }
            Err(error) => panic!("SIP registrar: {error}"),
        }
    }

    #[test]
    fn failed_sip_startup_joins_the_actor_before_returning() {
        use super::{Error, finish_worker_startup};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        };

        for tell_owner in [true, false] {
            let (ready, started) = mpsc::sync_channel(1);
            let exited = Arc::new(AtomicBool::new(false));
            let exit_guard = Arc::clone(&exited);
            let worker = std::thread::spawn(move || {
                if tell_owner {
                    ready.send(Err(Error::Owner)).unwrap();
                }
                drop(ready);
                exit_guard.store(true, Ordering::Release);
                Err(Error::Owner)
            });
            assert!(matches!(
                finish_worker_startup(started, worker),
                Err(Error::Owner)
            ));
            assert!(exited.load(Ordering::Acquire));
        }
    }

    #[test]
    fn occupied_sip_bind_retries_on_the_same_released_loopback_port() {
        use crate::sip_provider::{Account, Error, Settings};

        fn shutdown(account: Account) {
            account.shutdown().unwrap();
            wait_for("native SIP shutdown did not complete", || {
                account.service().unwrap();
                (account.status().unwrap().state == 7).then_some(())
            });
            drop(account);
        }

        let provider = provider();
        assert!(provider.can_originate());
        let occupied = socket();
        let binding = occupied.local_addr().unwrap();
        let registrar = socket();
        let endpoint = registrar.local_addr().unwrap();
        registrar
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let settings = Settings {
            generation: 7,
            expires: 60,
            bind: &binding.to_string(),
            next_hop: &endpoint.to_string(),
            registrar: &format!("sip:{endpoint}"),
            aor: &format!("sip:desk@{endpoint}"),
            username: "desk",
            password: "fixture-only",
        };
        let error = match provider.prepare(&settings) {
            Err(error) => error,
            Ok(unexpected) => {
                shutdown(unexpected);
                panic!("Sofia accepted a bind while the exclusive UDP socket was live");
            }
        };
        assert_eq!(error, Error::Status(-4));
        assert_eq!(error.to_string(), "SIP registration provider returned -4");
        assert!(receive_pending(&registrar, &mut [0; 8192]).is_none());
        drop(occupied);

        let account = provider.prepare(&settings).unwrap();
        assert_eq!(account.status().unwrap().state, 0);
        let mut wire = [0; 8192];
        assert!(receive_pending(&registrar, &mut wire).is_none());
        account.activate().unwrap();
        let mut exchange = || {
            account.service().unwrap();
            receive_pending(&registrar, &mut wire)
        };
        let (register, source) =
            wait_for("Sofia did not register on the retried port", &mut exchange);
        assert_eq!(source, binding);
        assert!(register.starts_with("REGISTER "));
        registrar
            .send_to(
                registrar::response(&register, 200, false).as_bytes(),
                source,
            )
            .unwrap();
        wait_for("retried SIP registration was not accepted", || {
            account.service().unwrap();
            (account.status().unwrap().state == 2).then_some(())
        });
        account.unregister().unwrap();
        let (withdrawal, source) = wait_for("Sofia did not withdraw the registration", exchange);
        assert_eq!(source, binding);
        assert_eq!(registrar::header(&withdrawal, "Expires"), "0");
        registrar
            .send_to(
                registrar::response(&withdrawal, 200, false).as_bytes(),
                source,
            )
            .unwrap();
        wait_for("SIP withdrawal did not complete", || {
            account.service().unwrap();
            (account.status().unwrap().state == 4).then_some(())
        });
        shutdown(account);
        drop(UdpSocket::bind(binding).unwrap());
    }

    #[test]
    fn unanswered_registration_and_expired_binding_shut_down_independently() {
        let provider = provider();
        for (granted, expires_during_service) in
            [(None, false), (Some(60), false), (Some(60), true)]
        {
            let registrar = socket();
            let mut registration = Entry::new(&provider, route(&registrar, 3, 7)).unwrap();
            let started = Instant::now();
            registration.activate(started).unwrap();
            let mut wire = [0; 8192];
            registrar
                .set_read_timeout(Some(Duration::from_millis(20)))
                .unwrap();
            let mut poll_registrar = |registration: &mut Entry, now| {
                registration.service(now);
                receive_pending(&registrar, &mut wire)
            };
            let (initial, contact) = wait_for("SIP provider did not send REGISTER", || {
                poll_registrar(&mut registration, Instant::now())
            });
            assert!(initial.starts_with("REGISTER "));
            assert_eq!(registration.last.state, 1);
            let media = socket();
            let offer =
                crate::sip::media::MediaDescription::offer(media.local_addr().unwrap(), 7).unwrap();
            let destination = format!("sip:741@{}", registrar.local_addr().unwrap());
            assert_eq!(
                registration.account.originate_call(&destination, &offer),
                Err(crate::sip_provider::Error::Status(-3))
            );
            assert!(registration.account.next_call().unwrap().is_none());

            let deadline = if let Some(seconds) = granted {
                registrar
                    .send_to(
                        registrar::response_with_expiry(&initial, 200, false, Some(seconds))
                            .as_bytes(),
                        contact,
                    )
                    .unwrap();
                if expires_during_service {
                    // The native success is ready for the host but has not renewed its lease.
                    let accepted = wait_for("SIP provider did not accept the binding", || {
                        registration.account.service().unwrap();
                        let status = registration.account.status().unwrap();
                        (status.state == 2).then_some(status)
                    });
                    assert_eq!(accepted.accepted_expires, u32::from(seconds));
                    assert_eq!(registration.last.state, 1);
                    registration.authentication.unwrap()
                } else {
                    wait_for("SIP binding was not registered", || {
                        registration.service(Instant::now());
                        (registration.last.state == 2).then_some(())
                    });
                    assert_eq!(registration.last.accepted_expires, u32::from(seconds));
                    assert!(registration.authentication.is_none());
                    registration.binding.unwrap()
                }
            } else {
                assert_eq!(registration.last.registrations, 0);
                assert!(registration.binding.is_none());
                assert_eq!(
                    registration.authentication,
                    Some(started + Duration::from_secs(30))
                );
                registration.authentication.unwrap()
            };

            let before = deadline - Duration::from_millis(1);
            assert!(!registration.expired(before));
            if expires_during_service {
                let prior = registration.last;
                let mut samples = [before, deadline].into_iter();
                registration.service_with_clock(before, &mut || samples.next().unwrap());
                assert!(samples.next().is_none());
                assert_eq!(
                    registration.last, prior,
                    "expired success was not published"
                );
            } else {
                registration.service(deadline);
            }
            assert_eq!(registration.shutdown, Some(deadline + SHUTDOWN_LIMIT));
            assert!(registration.authentication.is_none());
            assert!(registration.binding.is_none());
            registration.begin_shutdown(deadline + Duration::from_secs(1));
            assert_eq!(registration.shutdown, Some(deadline + SHUTDOWN_LIMIT));

            if granted.is_none() {
                // Let Sofia finish the unanswered native transaction during shutdown.
                registrar
                    .send_to(
                        registrar::response(&initial, 403, false).as_bytes(),
                        contact,
                    )
                    .unwrap();
            }
            wait_for("SIP context did not complete native shutdown", || {
                if let Some((packet, source)) = poll_registrar(&mut registration, deadline) {
                    assert_eq!(source, contact);
                    if registrar::header(&packet, "Expires") == "0" {
                        registrar
                            .send_to(registrar::response(&packet, 200, false).as_bytes(), source)
                            .unwrap();
                    }
                }
                registration.done.then_some(())
            });
            assert!(!registration.abandoned);
            assert!(registration.expired(deadline));
        }
    }

    #[test]
    fn typed_provider_failure_quiesces_an_unaccepted_registration() {
        let provider = provider();
        for retry_activation in [false, true] {
            let registrar = socket();
            let mut registration = Entry::new(&provider, route(&registrar, 3, 7)).unwrap();
            let now = Instant::now();
            registration.activate(now).unwrap();
            let pending = registration.last;
            assert_eq!(pending.state, 1);
            assert!(registration.authentication.is_some());

            if retry_activation {
                // The released provider only admits activation of a prepared account.
                assert!(matches!(
                    registration.activate(now),
                    Err(super::Error::Provider(_))
                ));
            } else {
                // The released provider rejects withdrawal of an unaccepted registration.
                let error = registration.account.unregister().unwrap_err();
                assert_eq!(error, crate::sip_provider::Error::Status(-3));
                registration.finish_service_turn(Err(error), now, &mut || {
                    panic!("a failed service turn must not sample a post-service time")
                });
            }
            assert_eq!(registration.last, pending);
            assert!(registration.authentication.is_none());
            assert!(registration.binding.is_none());
            assert_eq!(registration.shutdown, Some(now + SHUTDOWN_LIMIT));

            wait_for(
                "the failed SIP turn did not quiesce its native account",
                || {
                    registration.service(now);
                    registration.done.then_some(())
                },
            );
            assert!(!registration.abandoned);
            assert_eq!(
                registration.account.status(),
                Err(crate::sip_provider::Error::Contract)
            );
        }
    }

    #[test]
    fn failed_native_activation_rejects_selection_until_rollback() {
        use super::{Error, Provider, Worker};

        let registrar = socket();
        let mut failing_provider = provider();
        Provider::refuse_registration_for_test(&mut failing_provider);
        let mut worker = Worker::from_provider(failing_provider).unwrap();
        worker.apply(vec![route(&registrar, 3, 7)]).unwrap();
        wait_for(
            "SIP activation refusal was not published",
            || match worker.observe() {
                Err(Error::Call) => Some(()),
                Ok((false, _)) => None,
                other => panic!("unexpected SIP selection state: {other:?}"),
            },
        );

        worker.apply(Vec::new()).unwrap();
        wait_for("failed SIP selection did not roll back", || {
            let (ready, rows) = worker.observe().unwrap();
            assert!(rows.is_empty());
            ready.then_some(())
        });
        worker.stop().unwrap();

        registrar.set_nonblocking(true).unwrap();
        assert_eq!(
            registrar.recv_from(&mut [0; 1]).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    }

    #[test]
    fn delayed_registration_observations_respect_the_selected_owner_phase() {
        let registrar = socket();
        let mut registration = Entry::new(&provider(), route(&registrar, 3, 7)).unwrap();
        let now = Instant::now();
        let mut status = registration.account.status().unwrap();
        status.state = 4;
        registration.finish_service_turn(Ok(status), now, &mut || now);
        assert!(registration.shutdown.is_none());

        // An older ready observation cannot cancel an in-flight retirement deadline.
        registration.retiring = true;
        let deadline = registration.auth_deadline(now);
        registration.authentication = Some(deadline);
        status.state = 2;
        registration.finish_service_turn(Ok(status), now, &mut || now);
        assert_eq!(registration.authentication, Some(deadline));
        assert!(registration.shutdown.is_none());

        registration.begin_shutdown(now);
        wait_for("the observed registration owner did not stop", || {
            registration.service(now);
            registration.done.then_some(())
        });
        assert!(!registration.abandoned);
    }

    #[test]
    fn refused_native_shutdown_abandons_once_and_keeps_its_owner() {
        let registrar = socket();
        let mut refusing = provider();
        let restore_shutdown = super::Provider::refuse_shutdown_for_test(&mut refusing);
        let mut registration = Entry::new(&refusing, route(&registrar, 3, 7)).unwrap();
        let now = Instant::now();
        let prepared = registration.account.status().map(|status| status.state);

        registration.begin_shutdown(now);
        let first = (
            registration.done,
            registration.abandoned,
            registration.shutdown,
        );
        assert!(!registration.retiring && registration.blocks_outgoing_answer());
        registration.begin_shutdown(now + Duration::from_secs(1));
        let repeated = (
            registration.done,
            registration.abandoned,
            registration.shutdown,
        );
        let after_refusal = registration.account.status().map(|status| status.state);

        // Clean up through the released action before checking the refusal observations.
        let attempts = restore_shutdown(&registration.account).unwrap();
        wait_for("SIP context did not stop after restoring shutdown", || {
            registration.account.service().unwrap();
            (registration.account.status().unwrap().state == 7).then_some(())
        });
        registration.account.destroy().unwrap();

        assert_eq!(prepared, Ok(0));
        assert_eq!(after_refusal, prepared);
        assert_eq!(first, (true, true, None));
        assert_eq!(repeated, first);
        assert_eq!(attempts, 1);
        assert_eq!(
            registration.account.status(),
            Err(crate::sip_provider::Error::Contract)
        );
    }

    #[test]
    fn call_collection_failure_stops_the_account_before_failed_destroy() {
        let registrar = socket();
        let mut refusing = provider();
        super::Provider::refuse_retirement_operations_for_test(&mut refusing);
        let mut registration = Entry::new(&refusing, route(&registrar, 3, 7)).unwrap();
        let now = Instant::now();
        let prepared = registration.account.status().map(|status| status.state);

        registration.service_with_clock(now, &mut || now);
        let after_collection = (
            registration.shutdown,
            registration.done,
            registration.abandoned,
        );
        wait_for("SIP shutdown did not reach the failed destroy", || {
            registration.service_with_clock(now, &mut || now);
            registration.done.then_some(())
        });
        let terminal = registration.account.status().map(|status| status.state);
        let abandoned = registration.abandoned;

        // The second destroy uses the released callback on the same stopped owner.
        registration.account.destroy().unwrap();

        assert_eq!(prepared, Ok(0));
        assert_eq!(after_collection, (Some(now + SHUTDOWN_LIMIT), false, false));
        assert_eq!(terminal, Ok(7));
        assert!(abandoned);
        assert_eq!(
            registration.account.status(),
            Err(crate::sip_provider::Error::Contract)
        );
    }

    #[test]
    fn fresh_status_renews_a_binding_after_the_registration_counter_saturates() {
        let registrar = socket();
        let mut registration = Entry::new(&provider(), route(&registrar, 3, 7)).unwrap();
        let now = Instant::now();
        let accepted = super::Status {
            state: 2,
            generation: 7,
            sequence: u64::from(u32::MAX),
            sip_status: 200,
            accepted_expires: 60,
            registrations: u32::MAX,
            ..super::Status::default()
        };
        registration.record_status(accepted, now);
        assert_eq!(registration.binding, Some(now + Duration::from_secs(60)));

        let refresh = super::Status {
            sequence: accepted.sequence + 1,
            sip_status: 202,
            accepted_expires: 90,
            ..accepted
        };
        let refreshed = now + Duration::from_secs(1);
        registration.record_status(refresh, refreshed);
        let binding = Some(refreshed + Duration::from_secs(90));
        assert_eq!(registration.last, refresh);
        assert_eq!(registration.binding, binding);

        registration.record_status(refresh, refreshed + Duration::from_secs(1));
        assert_eq!(
            registration.binding, binding,
            "the same observation cannot renew"
        );

        registration.begin_shutdown(refreshed);
        wait_for("the dormant SIP context did not stop", || {
            registration.service(refreshed);
            registration.done.then_some(())
        });
        assert!(!registration.abandoned);
    }

    fn expire_unanswered_withdrawal(
        runtime: &tokio::runtime::Runtime,
        reactor: &mut super::Reactor,
    ) {
        let registrar = socket();
        registrar
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let initial_route = route(&registrar, 3, 7);
        let id = initial_route.account.account_id().to_string();
        reactor.apply(vec![initial_route]).unwrap();
        runtime.block_on(reactor.service());
        let incumbent = reactor.active[&id].clone();
        let mut registration = incumbent.borrow_mut();
        let mut wire = [0; 8192];
        let mut exchange = || {
            registration.service(Instant::now());
            receive_pending(&registrar, &mut wire)
        };
        let (initial, contact) = wait_for("SIP provider did not send REGISTER", &mut exchange);
        assert!(initial.starts_with("REGISTER "));
        registrar
            .send_to(registrar::response(&initial, 401, true).as_bytes(), contact)
            .unwrap();
        let (authenticated, source) =
            wait_for("SIP provider did not answer the challenge", exchange);
        assert_eq!(source, contact);
        assert!(registrar::header(&authenticated, "Authorization").contains("username=\"desk\""));
        registrar
            .send_to(
                registrar::response(&authenticated, 200, false).as_bytes(),
                contact,
            )
            .unwrap();
        wait_for("initial SIP binding did not register", || {
            registration.service(Instant::now());
            (registration.last.state == 2).then_some(())
        });

        drop(registration);
        reactor.apply(vec![route(&registrar, 3, 8)]).unwrap();
        let replacement = reactor.active[&id].clone();
        let mut registration = incumbent.borrow_mut();
        let (withdrawal, source) = wait_for("native SIP withdrawal was not sent", || {
            registration.service(Instant::now());
            receive_pending(&registrar, &mut wire)
        });
        assert_eq!(source, contact);
        assert_eq!(registrar::header(&withdrawal, "Expires"), "0");
        let expires = registration.authentication.unwrap();
        registration.retire(expires - Duration::from_secs(1));
        assert_eq!(registration.authentication, Some(expires));

        // Withhold the withdrawal response, then advance the registration owner's clock.
        registration.service(expires);
        let shutdown_deadline = expires + SHUTDOWN_LIMIT;
        assert_eq!(registration.shutdown, Some(shutdown_deadline));
        assert_eq!(registration.account.status().unwrap().state, 6);
        assert!(!registration.expired(shutdown_deadline - Duration::from_millis(1)));
        registration.service(shutdown_deadline);
        assert!(registration.done && registration.abandoned);
        assert!(registration.account.destroy().is_err());
        drop(registration);

        // Finish retirement, then give the prepared replacement a normal activation turn.
        runtime.block_on(reactor.service());
        runtime.block_on(reactor.service());
        assert!(reactor.retiring.is_empty());
        assert_eq!(replacement.borrow().account.status().unwrap().state, 0);

        // Drain that same native context explicitly because the owner retained it.
        let registration = incumbent.borrow();
        registrar
            .send_to(
                registrar::response(&withdrawal, 200, false).as_bytes(),
                contact,
            )
            .unwrap();
        wait_for(
            "SIP provider did not drain after the held withdrawal",
            || {
                registration.account.service().unwrap();
                if let Some((packet, source)) = receive_pending(&registrar, &mut wire) {
                    assert_eq!(source, contact);
                    assert_eq!(registrar::header(&packet, "Expires"), "0");
                    registrar
                        .send_to(registrar::response(&packet, 200, false).as_bytes(), source)
                        .unwrap();
                }
                (registration.account.status().unwrap().state == 7).then_some(())
            },
        );
        registration.account.destroy().unwrap();
        drop(registration);
    }

    #[test]
    fn unanswered_withdrawal_leaves_native_owner_until_shutdown_completes() {
        use super::{Error, Reactor, Worker, calls, mailbox, mpsc};
        use std::{sync::Arc, thread};

        let provider = provider();
        let catalog = Arc::new(crate::sip::codec::load_catalog().unwrap());
        let (sender, receiver) = mailbox::channel(1);
        let (incoming, receipts) = mpsc::sync_channel(8);
        let client = calls::Client::new(sender.clone());
        let (ready, retired) = mpsc::sync_channel(0);
        let thread = {
            let provider = Arc::clone(&provider);
            let catalog = Arc::clone(&catalog);
            let client = client.clone();
            thread::spawn(move || {
                client.owner.set(thread::current().id()).unwrap();
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let mut reactor = Reactor::new(provider, client, incoming, catalog);
                expire_unanswered_withdrawal(&runtime, &mut reactor);
                ready.send(()).unwrap();
                runtime.block_on(reactor.run(receiver))
            })
        };
        retired.recv_timeout(Duration::from_secs(30)).unwrap();
        let mut worker = Worker {
            sender,
            thread: Some(thread),
            _provider: provider,
            _catalog: catalog,
            stop_failed: false,
            incoming: receipts,
            client,
        };
        assert_eq!(worker.observe(), Err(Error::Shutdown));
        let error = worker.stop().unwrap_err();
        assert_eq!(error, Error::Shutdown);
        assert_eq!(
            error.to_string(),
            "SIP shutdown did not quiesce; provider lease retained"
        );

        let departed = worker.observe().unwrap_err();
        assert_eq!(departed, Error::Owner);
        assert_eq!(
            departed.to_string(),
            "SIP registration owner is unavailable"
        );
        assert_eq!(worker.stop(), Err(Error::Shutdown));
    }
}

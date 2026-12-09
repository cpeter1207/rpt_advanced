//! Each configured private listener has one serialized account owner. Calls retain the
//! provider's native executor and never allocate a signaling thread per audio session.
use super::{Call, IaxClient, Listener, ProviderCall, listener::PendingDial};
use crate::{
    Error, JitterProvider,
    accounts::Route,
    calls::PrivateCall,
    selection::{DialReply, Incoming},
};
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

type CallResult = SyncSender<DialReply>;

struct PendingCall {
    dial: PendingDial,
    cancel: Arc<AtomicBool>,
    reply: CallResult,
}

fn adopt_call(
    owned: ProviderCall,
    selected: &Route,
    jitter: &Arc<JitterProvider>,
    delays: [u32; 3],
    calls: &mut Vec<Weak<Call>>,
) -> Result<PrivateCall, Error> {
    let call = Call::new(owned, selected, Arc::clone(jitter), delays)?;
    calls.push(Arc::downgrade(&call));
    Ok(PrivateCall::iax(call))
}

enum Request {
    Refresh,
    Withdraw,
    Policy([u32; 3], SyncSender<Result<(), Error>>),
    Dial(String, Arc<AtomicBool>, CallResult),
}
/// The selected account owns this exact queue and registration-state fence. The frontend
/// retries a full queue on its next control tick, leaving the selection worker free.
pub(crate) struct DialHandoff {
    commands: SyncSender<Request>,
    observed: Arc<AtomicU32>,
    pending: Option<Request>,
}

impl DialHandoff {
    pub(crate) fn submit(&mut self) -> Result<bool, Error> {
        if self.observed.load(Ordering::Acquire) != 2 {
            return Err(Error::Retired);
        }
        let request = self.pending.take().ok_or(Error::Retired)?;
        match self.commands.try_send(request) {
            Ok(()) => Ok(true),
            Err(mpsc::TrySendError::Full(request)) => {
                self.pending = Some(request);
                Ok(false)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => Err(Error::Retired),
        }
    }
}

fn listener_address(remote: SocketAddr) -> SocketAddr {
    match remote {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    }
}

struct Account {
    route: Arc<Route>,
    observed: Arc<AtomicU32>,
    commands: SyncSender<Request>,
    retiring: bool,
    policy_uncertain: bool,
    thread: Option<JoinHandle<Result<(), Error>>>,
}
impl Account {
    fn open(
        client: IaxClient,
        route: Arc<Route>,
        jitter: Arc<JitterProvider>,
        incoming: Incoming,
    ) -> Result<Self, Error> {
        let (commands, receiver) = mpsc::sync_channel(8);
        let observed = Arc::new(AtomicU32::new(1));
        let state = Arc::clone(&observed);
        let selected = Arc::clone(&route);
        let thread = thread::Builder::new()
            .name("private-iax-account".into())
            .spawn(move || {
                let result = (|| {
                    let bind = listener_address(selected.remote);
                    let mut listener = Listener::bind(client, Arc::clone(&selected), bind)
                        .map_err(|_| Error::Provider)?;
                    let mut refresh = true;
                    let mut retiring = false;
                    let mut delays = selected.account.jitter_ms();
                    let mut calls = Vec::<Weak<Call>>::new();
                    let mut pending = Vec::<PendingCall>::new();
                    let supports_pending_dial = listener.supports_pending_dial();
                    loop {
                        calls.retain(|call| call.strong_count() != 0);
                        if refresh || (!retiring && listener.refresh_due()) {
                            refresh = false;
                            state.store(1, Ordering::Release);
                            state.store(
                                if listener.register(false, 5000).is_ok() {
                                    2
                                } else {
                                    4
                                },
                                Ordering::Release,
                            );
                        }
                        match receiver.recv_timeout(Duration::from_millis(5)) {
                            Ok(Request::Withdraw) => {
                                retiring = true;
                                state.store(3, Ordering::Release);
                                for attempt in &pending {
                                    attempt.dial.cancel();
                                }
                                // Even a lost prior response may represent a live remote account.
                                // Keep the native listener available to retry a failed release.
                                if listener.register(true, 5000).is_ok() {
                                    listener.withdraw_local().map_err(|_| Error::Provider)?;
                                    return Ok(());
                                }
                                state.store(4, Ordering::Release);
                            }
                            // Selection queues refresh and policy before withdrawal on this owner.
                            Ok(Request::Refresh) => refresh = true,
                            Ok(Request::Policy(next, reply)) => {
                                let mut touched = Vec::new();
                                let mut result = Ok(());
                                // Weak references never keep a retired native peer alive.
                                for call in calls.iter().filter_map(Weak::upgrade) {
                                    if let Err(error) = call.change_delays(next) {
                                        result = Err(error);
                                        break;
                                    }
                                    touched.push(call);
                                }
                                if result.is_ok() {
                                    delays = next;
                                } else {
                                    for call in touched.into_iter().rev() {
                                        result = call.change_delays(delays).and(result);
                                    }
                                }
                                let _ = reply.send(result);
                            }
                            Ok(Request::Dial(destination, cancel, reply)) => {
                                if retiring || cancel.load(Ordering::Acquire) {
                                    let _ = reply.send(DialReply::Final(Err(Error::Retired)));
                                } else if supports_pending_dial {
                                    let attempt = pending
                                        .try_reserve(1)
                                        .map_err(|_| Error::Provider)
                                        .and_then(|()| {
                                            listener
                                                .begin_dial(&destination)
                                                .map_err(|_| Error::Provider)
                                        });
                                    match attempt {
                                        Ok(dial) => pending.push(PendingCall {
                                            dial,
                                            cancel,
                                            reply,
                                        }),
                                        Err(error) => {
                                            let _ = reply.send(DialReply::Final(Err(error)));
                                        }
                                    }
                                } else {
                                    // Older ABI2 providers expose only synchronous origination.
                                    let call = listener
                                        .dial(&destination)
                                        .map_err(|_| Error::Provider)
                                        .and_then(|call| {
                                            adopt_call(call, &selected, &jitter, delays, &mut calls)
                                        });
                                    if !cancel.load(Ordering::Acquire) {
                                        let _ = reply.send(DialReply::Final(call));
                                    }
                                }
                            }
                            Err(RecvTimeoutError::Disconnected) => return Err(Error::Retired),
                            Err(RecvTimeoutError::Timeout) => {}
                        }
                        pending.retain_mut(|attempt| {
                            let retired = retiring || listener.registered().is_none();
                            if retired || attempt.cancel.load(Ordering::Acquire) {
                                attempt.dial.cancel();
                            }
                            let call = match listener.poll_dial(&mut attempt.dial) {
                                Ok(None) => return true,
                                Ok(Some(call)) => {
                                    adopt_call(call, &selected, &jitter, delays, &mut calls)
                                }
                                Err(_) if retired => Err(Error::Retired),
                                Err(_) => Err(Error::Provider),
                            };
                            if !attempt.cancel.load(Ordering::Acquire) {
                                let _ = attempt.reply.send(DialReply::Final(call));
                            }
                            false
                        });
                        if !retiring && listener.registered().is_some() {
                            match listener.poll() {
                                Ok(Some(call)) => {
                                    if let Ok(call) =
                                        adopt_call(call, &selected, &jitter, delays, &mut calls)
                                    {
                                        incoming(call);
                                    }
                                }
                                Ok(None) => {}
                                Err(_) => {
                                    state.store(4, Ordering::Release);
                                    return Err(Error::Provider);
                                }
                            }
                        }
                    }
                })();
                state.store(if result.is_ok() { 0 } else { 4 }, Ordering::Release);
                result
            })
            .map_err(|_| Error::Provider)?;
        Ok(Self {
            route,
            observed,
            commands,
            retiring: false,
            policy_uncertain: false,
            thread: Some(thread),
        })
    }
    fn retain(&mut self, next: &Arc<Route>) -> Result<(), Error> {
        if self.policy_uncertain || self.route.account.jitter_ms() != next.account.jitter_ms() {
            let (reply, result) = mpsc::sync_channel(1);
            self.commands
                .try_send(Request::Policy(next.account.jitter_ms(), reply))
                .map_err(|_| Error::Provider)?;
            self.policy_uncertain = true;
            result.recv().map_err(|_| Error::Provider)??;
            self.policy_uncertain = false;
        }
        self.route = Arc::clone(next);
        Ok(())
    }
    fn withdraw(&mut self) -> Result<(), Error> {
        if !self.retiring || self.observed.load(Ordering::Acquire) == 4 {
            self.commands
                .try_send(Request::Withdraw)
                .map_err(|_| Error::Provider)?;
            self.retiring = true;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Bank {
    accounts: BTreeMap<String, Account>,
    desired: BTreeMap<String, Arc<Route>>,
    failure: bool,
}
impl Bank {
    pub(crate) fn select(&mut self, next: BTreeMap<String, Arc<Route>>) -> Result<(), Error> {
        for (key, route) in &next {
            if self.accounts.get(key).is_some_and(|a| {
                a.route.generation() == route.generation()
                    && !a.route.account.same_registration(&route.account)
            }) {
                return Err(Error::Input);
            }
        }
        let mut touched = Vec::new();
        for (key, route) in &next {
            let Some(old) = self
                .accounts
                .get_mut(key)
                .filter(|a| !a.retiring && a.route.generation() == route.generation())
            else {
                continue;
            };
            let prior = Arc::clone(&old.route);
            if let Err(error) = old.retain(route) {
                let mut result = Err(error);
                for (id, prior) in touched.into_iter().rev() {
                    result = self
                        .accounts
                        .get_mut(&id)
                        .expect("same native selection")
                        .retain(&prior)
                        .and(result);
                }
                return result;
            }
            touched.push((key.clone(), prior));
        }
        self.desired = next;
        self.failure = false;
        for (id, a) in &mut self.accounts {
            if !self
                .desired
                .get(id)
                .is_some_and(|n| Arc::ptr_eq(n, &a.route))
                || a.retiring
            {
                a.withdraw()?;
            } else if a.observed.load(Ordering::Acquire) == 4 {
                a.commands
                    .try_send(Request::Refresh)
                    .map_err(|_| Error::Provider)?;
            }
        }
        Ok(())
    }
    pub(crate) fn service(
        &mut self,
        client: Option<&IaxClient>,
        jitter: &Arc<JitterProvider>,
        incoming: &Incoming,
    ) -> Result<(), Error> {
        self.service_with_start(client, jitter, incoming, Account::open)
    }

    fn service_with_start(
        &mut self,
        client: Option<&IaxClient>,
        jitter: &Arc<JitterProvider>,
        incoming: &Incoming,
        mut start: impl FnMut(
            IaxClient,
            Arc<Route>,
            Arc<JitterProvider>,
            Incoming,
        ) -> Result<Account, Error>,
    ) -> Result<(), Error> {
        let completed: Vec<_> = self
            .accounts
            .iter()
            .filter(|(_, a)| a.thread.as_ref().is_some_and(|j| j.is_finished()))
            .map(|(id, _)| id.clone())
            .collect();
        for id in completed {
            let a = self.accounts.get_mut(&id).expect("observed retained owner");
            let job = a.thread.take().expect("completed native owner");
            if !matches!(job.join(), Ok(Ok(()))) {
                self.failure = true;
                continue;
            }
            self.accounts.remove(&id);
        }
        if self.failure {
            return Err(Error::Provider);
        }
        for (id, route) in &self.desired {
            if !self.accounts.contains_key(id) {
                let account = start(
                    client.ok_or(Error::Provider)?.clone(),
                    Arc::clone(route),
                    Arc::clone(jitter),
                    Arc::clone(incoming),
                )?;
                self.accounts.insert(id.clone(), account);
            }
        }
        Ok(())
    }
    pub(crate) fn states(&self) -> (bool, Vec<(String, u64, u32)>) {
        let mut ready = !self.failure && self.accounts.len() == self.desired.len();
        let mut states = Vec::with_capacity(self.accounts.len());
        for (id, a) in &self.accounts {
            let observed = a.observed.load(Ordering::Acquire);
            ready &= !a.retiring
                && observed == 2
                && self
                    .desired
                    .get(id)
                    .is_some_and(|n| Arc::ptr_eq(n, &a.route));
            states.push((id.clone(), a.route.generation(), observed));
        }
        (ready, states)
    }
    pub(crate) fn dial(
        &self,
        port: &str,
        id: &str,
        generation: u64,
        destination: String,
        cancel: Arc<AtomicBool>,
        result: CallResult,
    ) -> Result<DialHandoff, Error> {
        let a = self
            .accounts
            .get(id)
            .filter(|a| {
                !a.retiring
                    && a.route.generation() == generation
                    && a.route.account.port_id().to_string() == port
                    && a.observed.load(Ordering::Acquire) == 2
            })
            .ok_or(Error::Retired)?;
        Ok(DialHandoff {
            commands: a.commands.clone(),
            observed: Arc::clone(&a.observed),
            pending: Some(Request::Dial(destination, cancel, result)),
        })
    }
    pub(crate) fn empty(&self) -> bool {
        self.accounts.is_empty() && self.desired.is_empty() && !self.failure
    }
}

#[cfg(test)]
mod dial_tests {
    use super::*;
    use crate::phone::{AccountRow, PreparedAccount, Protocol};

    impl Bank {
        // The rendezvous leaves the account ready while the fixture queues its next commands.
        pub(crate) fn hold_policy_ack_for_test(
            &self,
            id: &str,
        ) -> mpsc::Receiver<Result<(), Error>> {
            let account = &self.accounts[id];
            let (ack, receipt) = mpsc::sync_channel(0);
            let current = account.route.account.jitter_ms();
            assert!(
                account
                    .commands
                    .try_send(Request::Policy(current, ack))
                    .is_ok()
            );
            receipt
        }
    }

    fn route(id: u8, jitter_ms: [u32; 3]) -> Arc<Route> {
        route_at(id, jitter_ms, "127.0.0.1:4569".parse().unwrap())
    }

    fn route_at(id: u8, jitter_ms: [u32; 3], remote: SocketAddr) -> Arc<Route> {
        let account = PreparedAccount::copy(AccountRow {
            port_id: [1; 16],
            account_id: [id; 16],
            generation: 7,
            protocol: Protocol::Iax2,
            server: &remote.ip().to_string(),
            port: remote.port(),
            username: "fixture",
            credential: b"fixture-only",
            jitter_ms,
        })
        .unwrap();
        Arc::new(Route::new(Arc::new(account), remote).unwrap())
    }

    #[test]
    fn the_listener_binds_an_ephemeral_wildcard_in_the_registrar_address_family() {
        let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, 4569));
        let v6 = std::net::SocketAddrV6::new("fe80::1".parse().unwrap(), 4569, 31, 3);
        assert_eq!(
            listener_address(v4),
            "0.0.0.0:0".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            listener_address(v6.into()),
            "[::]:0".parse::<SocketAddr>().unwrap()
        );
    }

    #[test]
    fn an_account_worker_start_failure_leaves_the_route_pending() {
        let client = IaxClient::open(
            std::path::Path::new("librptadviax2.so.2"),
            std::path::Path::new("librptadv_codec_g711.so.1"),
        )
        .unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        let jitter = unsafe { JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let incoming: Incoming = Arc::new(|_| panic!("the worker failed to start"));
        let route = route(2, [20, 40, 100]);
        let id = route.account.account_id().to_string();
        let mut bank = Bank::default();
        bank.select(BTreeMap::from([(id.clone(), Arc::clone(&route))]))
            .unwrap();
        let mut starts = 0;
        let result = bank.service_with_start(Some(&client), &jitter, &incoming, |_, next, _, _| {
            starts += 1;
            assert!(Arc::ptr_eq(&next, &route));
            Err(Error::Provider)
        });
        assert_eq!(starts, 1);
        assert_eq!(result, Err(Error::Provider));
        assert_eq!(bank.states(), (false, Vec::new()));
        assert!(bank.accounts.is_empty());
        assert!(Arc::ptr_eq(&bank.desired[&id], &route));
    }

    #[test]
    fn losing_the_account_command_owner_joins_the_unconfirmed_native_registration() {
        use std::{net::UdpSocket, path::Path, time::Instant};

        let remote = match UdpSocket::bind("[::1]:0") {
            Ok(socket) => socket,
            Err(e)
                if e.kind() == std::io::ErrorKind::AddrNotAvailable
                    || e.raw_os_error() == Some(libc::EAFNOSUPPORT) =>
            {
                UdpSocket::bind("127.0.0.1:0").unwrap()
            }
            Err(e) => panic!("cannot bind the test registrar: {e}"),
        };
        remote
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let endpoint = remote.local_addr().unwrap();
        let client = IaxClient::open(
            Path::new("librptadviax2.so.2"),
            Path::new("librptadv_codec_g711.so.1"),
        )
        .unwrap();
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: the fixture uses the same released SDK jitter provider as its neighbors.
        let jitter = unsafe { JitterProvider::load(Path::new(&path)) }.unwrap();
        let mut account = Account::open(
            client,
            route_at(2, [20, 40, 100], endpoint),
            jitter,
            Arc::new(|_| panic!("unregistered account admitted a call")),
        )
        .unwrap();

        // Observe the native registration on the wire without granting it a remote lease.
        let (bytes, local) = remote.recv_from(&mut [0u8; 1024]).unwrap();
        assert!(bytes > 0);
        assert_eq!(local.ip(), endpoint.ip());
        let observed = Arc::clone(&account.observed);
        let worker = account.thread.take().unwrap();
        drop(account);
        let deadline = Instant::now() + Duration::from_secs(8);
        while !worker.is_finished() {
            assert!(
                Instant::now() < deadline,
                "unconfirmed registration outlived its command owner"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(worker.join().unwrap(), Err(Error::Retired));
        assert_eq!(observed.load(Ordering::Acquire), 4);
        assert_eq!(UdpSocket::bind(local).unwrap().local_addr().unwrap(), local);
    }

    #[test]
    fn a_refused_dial_keeps_registration_until_an_admission_poll_fails() {
        use crate::{
            abi,
            calls::{echo_account_generation, incoming_offer_pbx},
            iax::{
                ServerAccept, ServerAuthorize,
                records::{ProviderAccept, ProviderAuthorize},
            },
        };
        use std::{ffi::c_void, path::Path, sync::Mutex, time::Instant};

        type NativePoll = unsafe extern "C" fn(
            *mut c_void,
            u32,
            ServerAuthorize,
            ServerAccept,
            ProviderAuthorize,
            ProviderAccept,
            *mut c_void,
        ) -> i32;
        static NATIVE_POLL: Mutex<Option<NativePoll>> = Mutex::new(None);
        static FAIL_NEXT_POLL: AtomicBool = AtomicBool::new(false);
        static EGRESS_REFUSED: AtomicBool = AtomicBool::new(false);

        unsafe extern "C" fn refuse_egress(_: *mut c_void, epoch: *mut u64) -> i32 {
            // SAFETY: the native call constructor supplied this writable epoch output.
            unsafe { epoch.write(0) };
            EGRESS_REFUSED.store(true, Ordering::Release);
            -1
        }

        unsafe extern "C" fn busy_dial(
            _: *mut c_void,
            _: *const abi::rptadv_iax2_provider_dial_options_v1,
            token: *mut *mut c_void,
        ) -> i32 {
            // SAFETY: begin receives the caller's writable token output.
            unsafe { token.write(std::ptr::null_mut()) };
            -6 // The released provider reports a busy dial before transferring a token.
        }
        unsafe extern "C" fn poll(
            server: *mut c_void,
            now: u32,
            authorize: ServerAuthorize,
            accept: ServerAccept,
            provider_authorize: ProviderAuthorize,
            provider_accept: ProviderAccept,
            context: *mut c_void,
        ) -> i32 {
            if FAIL_NEXT_POLL.swap(false, Ordering::AcqRel) {
                return -1;
            }
            let native = NATIVE_POLL.lock().unwrap().unwrap();
            // SAFETY: forward the arguments unchanged to this live listener's released callback.
            unsafe {
                native(
                    server,
                    now,
                    authorize,
                    accept,
                    provider_authorize,
                    provider_accept,
                    context,
                )
            }
        }

        let (mut offer, port) = incoming_offer_pbx();
        let row = Arc::new(echo_account_generation(port, 17, [20, 40, 100]));
        let route = Arc::new(Route::new(row, SocketAddr::from(([127, 0, 0, 1], port))).unwrap());
        let mut client = IaxClient::open(
            Path::new("librptadviax2.so.2"),
            Path::new("librptadv_codec_g711.so.1"),
        )
        .unwrap();
        let owner = Arc::get_mut(&mut client.0).unwrap();
        owner.provider_dial.as_mut().unwrap().begin = Some(busy_dial);
        *NATIVE_POLL.lock().unwrap() = owner.server.poll_accounts.replace(poll);
        owner.api.retire_egress = Some(refuse_egress);
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: the same released jitter provider is retained for the worker's lifetime.
        let jitter = unsafe { JitterProvider::load(Path::new(&path)) }.unwrap();
        let mut account = Account::open(
            client,
            route,
            jitter,
            Arc::new(|_| panic!("a peer with failed egress setup reached the host")),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while account.observed.load(Ordering::Acquire) != 2 {
            assert!(Instant::now() < deadline, "account did not register");
            thread::sleep(Duration::from_millis(5));
        }

        offer();
        let deadline = Instant::now() + Duration::from_secs(6);
        while !EGRESS_REFUSED.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "the admitted peer did not reach egress setup"
            );
            thread::sleep(Duration::from_millis(5));
        }
        // The same account must still service this dial after discarding the inbound peer.
        let (reply, receipt) = mpsc::sync_channel(1);
        let request = Request::Dial("999".into(), Arc::new(AtomicBool::new(false)), reply);
        assert!(account.commands.try_send(request).is_ok());
        assert!(matches!(
            receipt.recv_timeout(Duration::from_secs(2)),
            Ok(DialReply::Final(Err(Error::Provider)))
        ));
        assert_eq!(account.observed.load(Ordering::Acquire), 2);

        FAIL_NEXT_POLL.store(true, Ordering::Release);
        let worker = account.thread.take().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !worker.is_finished() {
            assert!(
                Instant::now() < deadline,
                "failed poll did not stop the account worker"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(worker.join().unwrap(), Err(Error::Provider));
        *NATIVE_POLL.lock().unwrap() = None;
        assert_eq!(account.observed.load(Ordering::Acquire), 4);
        assert!(!FAIL_NEXT_POLL.load(Ordering::Acquire));
    }

    #[test]
    fn failed_worker_retirement_keeps_its_account_owner_and_refuses_reopening() {
        let prior = route(2, [20, 60, 120]);
        let id = prior.account.account_id().to_string();
        let saved = BTreeMap::from([(id.clone(), Arc::clone(&prior))]);
        let mut bank = Bank::default();
        bank.select(saved.clone()).unwrap();
        assert!(!bank.empty(), "a desired account awaits its native owner");

        let observed = Arc::new(AtomicU32::new(2));
        let worker_state = Arc::clone(&observed);
        let (commands, owner) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            assert!(matches!(
                owner.recv_timeout(Duration::from_secs(2)).unwrap(),
                Request::Withdraw
            ));
            worker_state.store(4, Ordering::Release);
            Err(Error::Provider)
        });
        bank.accounts.insert(
            id.clone(),
            Account {
                route: prior,
                observed: Arc::clone(&observed),
                commands,
                retiring: false,
                policy_uncertain: false,
                thread: Some(worker),
            },
        );
        assert!(bank.states().0);

        bank.select(BTreeMap::new()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while !bank.accounts[&id].thread.as_ref().unwrap().is_finished() {
            assert!(std::time::Instant::now() < deadline, "owner did not end");
            thread::yield_now();
        }

        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: the test uses the same released provider as the other native tests.
        let jitter = unsafe { JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let incoming: Incoming = Arc::new(|_| panic!("no incoming call is expected"));
        assert_eq!(bank.service(None, &jitter, &incoming), Err(Error::Provider));
        assert_eq!(bank.states(), (false, vec![(id.clone(), 7, 4)]));
        assert!(!bank.empty());
        assert!(bank.accounts[&id].retiring);
        assert!(bank.accounts[&id].thread.is_none());

        assert_eq!(bank.select(saved), Err(Error::Provider));
        // Retry cannot replace a row whose previous provider retirement is unresolved.
        bank.service(None, &jitter, &incoming).unwrap();
        assert!(Arc::ptr_eq(&bank.accounts[&id].observed, &observed));
        assert_eq!(bank.states(), (false, vec![(id, 7, 4)]));
    }

    #[test]
    fn group_policy_failure_requires_repair_before_reporting_ready() {
        let saved_delays = [20, 60, 120];
        let requested_delays = [30, 80, 160];
        let mut bank = Bank::default();
        let mut saved = BTreeMap::new();
        let mut requested = BTreeMap::new();
        let mut owners = Vec::new();
        for id in [2, 3] {
            let current = route(id, saved_delays);
            let name = current.account.account_id().to_string();
            let (commands, owner) = mpsc::sync_channel(1);
            bank.accounts.insert(
                name.clone(),
                Account {
                    route: Arc::clone(&current),
                    observed: Arc::new(AtomicU32::new(2)),
                    commands,
                    retiring: false,
                    policy_uncertain: false,
                    thread: None,
                },
            );
            saved.insert(name.clone(), current);
            requested.insert(name, route(id, requested_delays));
            owners.push(owner);
        }
        bank.desired = saved.clone();
        assert!(bank.states().0);

        let receive_policy = |owner: &mpsc::Receiver<Request>, expected, result| {
            let Request::Policy(delays, reply) =
                owner.recv_timeout(Duration::from_secs(2)).unwrap()
            else {
                panic!("expected an IAX policy command");
            };
            assert_eq!(delays, expected);
            reply.send(result).unwrap();
        };
        let [first, second] = <[_; 2]>::try_from(owners).ok().unwrap();
        thread::scope(|scope| {
            scope.spawn(move || {
                receive_policy(&first, requested_delays, Ok(()));
                receive_policy(&first, saved_delays, Err(Error::Provider));
                receive_policy(&first, saved_delays, Ok(()));
            });
            scope.spawn(move || {
                receive_policy(&second, requested_delays, Err(Error::Input));
                receive_policy(&second, saved_delays, Ok(()));
            });

            assert_eq!(bank.select(requested), Err(Error::Provider));
            assert!(!bank.states().0);
            for (name, previous) in &saved {
                assert!(Arc::ptr_eq(&bank.desired[name], previous));
                assert!(bank.accounts[name].policy_uncertain);
            }

            bank.select(saved).unwrap();
            assert!(bank.states().0);
            assert!(
                bank.accounts
                    .values()
                    .all(|account| !account.policy_uncertain)
            );
        });
    }

    #[test]
    fn a_frontend_dial_waits_for_its_selected_iax_account_or_retires() {
        for withdraw in [false, true] {
            let (commands, owner) = mpsc::sync_channel(1);
            let observed = Arc::new(AtomicU32::new(2));
            assert!(commands.try_send(Request::Refresh).is_ok());
            let row = Arc::clone(&route(2, [20, 40, 100]).account);
            let (host, mut attempt) =
                crate::selection::dial_tests::forward_iax_dial(row, |number, cancel, result| {
                    DialHandoff {
                        commands,
                        observed: Arc::clone(&observed),
                        pending: Some(Request::Dial(number, cancel, result)),
                    }
                });
            assert!(attempt.poll(&host).unwrap().is_none());
            assert!(matches!(owner.try_recv(), Ok(Request::Refresh)));
            if withdraw {
                observed.store(3, Ordering::Release);
                assert!(matches!(attempt.poll(&host), Err(Error::Retired)));
            } else {
                assert!(attempt.poll(&host).unwrap().is_none());
                let Request::Dial(number, cancelled, answer) = owner.try_recv().unwrap() else {
                    panic!("expected the retained account dial");
                };
                assert_eq!(number, "1842");
                assert!(!cancelled.load(Ordering::Acquire));
                assert!(
                    answer
                        .try_send(DialReply::Final(Err(Error::Provider)))
                        .is_ok()
                );
                assert!(matches!(attempt.poll(&host), Err(Error::Provider)));
            }
            assert!(matches!(
                owner.try_recv(),
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected)
            ));
        }
    }

    #[test]
    fn a_backpressured_dial_retires_when_the_command_receiver_closes() {
        let (commands, owner) = mpsc::sync_channel(1);
        let (reply, receipt) = mpsc::sync_channel(1);
        assert!(commands.try_send(Request::Refresh).is_ok());
        let mut dial = DialHandoff {
            commands,
            observed: Arc::new(AtomicU32::new(2)),
            pending: Some(Request::Dial(
                "1842".into(),
                Arc::new(AtomicBool::new(false)),
                reply,
            )),
        };

        assert_eq!(dial.submit(), Ok(false));
        assert!(matches!(receipt.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(owner);
        assert_eq!(dial.submit(), Err(Error::Retired));
        assert!(matches!(
            receipt.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn full_iax_account_handoff_retains_one_exact_dial_and_rechecks_registration() {
        let (commands, owner) = mpsc::sync_channel(1);
        let observed = Arc::new(AtomicU32::new(2));
        let cancel = Arc::new(AtomicBool::new(false));
        let (result, response) = mpsc::sync_channel(1);
        assert!(commands.try_send(Request::Refresh).is_ok());
        let mut handoff = DialHandoff {
            commands: commands.clone(),
            observed: Arc::clone(&observed),
            pending: Some(Request::Dial("1842".into(), Arc::clone(&cancel), result)),
        };
        assert_eq!(handoff.submit(), Ok(false));
        assert!(matches!(owner.try_recv(), Ok(Request::Refresh)));
        assert_eq!(handoff.submit(), Ok(true));
        let Request::Dial(number, flag, result) = owner.try_recv().unwrap() else {
            panic!("expected dial")
        };
        assert_eq!(number, "1842");
        assert!(Arc::ptr_eq(&flag, &cancel));
        assert!(result.send(DialReply::Final(Err(Error::Provider))).is_ok());
        assert!(matches!(
            response.try_recv(),
            Ok(DialReply::Final(Err(Error::Provider)))
        ));
        let (result, _response) = mpsc::sync_channel(1);
        let mut stale = DialHandoff {
            commands,
            observed: Arc::clone(&observed),
            pending: Some(Request::Dial("1843".into(), flag, result)),
        };
        observed.store(3, Ordering::Release);
        assert_eq!(stale.submit(), Err(Error::Retired));
        assert!(matches!(owner.try_recv(), Err(mpsc::TryRecvError::Empty)));
    }
}

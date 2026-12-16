//! Peer registration is synchronized separately from the native media-owner callback.
use super::*;
use crate::iax::playout::{PlayoutControl, Receipt};
use std::net::{IpAddr, SocketAddr};

#[derive(Clone, Copy, Eq, PartialEq)]
enum Attachment {
    Prepared,
    Attaching,
    Attached,
    Retiring,
}

struct Entry {
    authority: Authority,
    delays: Delays,
    phase: Attachment,
    control: PlayoutControl,
    queued: Option<(Delays, Receipt)>,
}

#[derive(Default)]
pub(super) struct PeerRegistry {
    next: u64,
    entries: BTreeMap<NonZeroU64, Entry>,
    fenced: BTreeSet<Station>,
}

impl PeerRegistry {
    pub(super) fn fence(&mut self, affected: &BTreeSet<Station>) {
        self.fenced.clone_from(affected);
    }
    pub(super) fn released(&mut self) {
        self.fenced.clear();
    }
    pub(super) fn drained(&self, selected: &Rows) -> bool {
        self.entries.values().all(|entry| {
            !self.fenced.contains(&entry.authority.station)
                || (entry.phase != Attachment::Retiring
                    && selected
                        .get(&entry.authority.station)
                        .is_some_and(|row| row.authority == entry.authority))
        })
    }

    pub(super) fn adjust(&mut self, selected: &Rows, reversing: bool) -> Result<bool, ()> {
        let mut ready = true;
        for entry in self
            .entries
            .values_mut()
            .filter(|e| self.fenced.contains(&e.authority.station))
        {
            if entry.phase == Attachment::Retiring {
                continue;
            }
            if entry.phase == Attachment::Attaching {
                ready = false;
                continue;
            }
            let target = selected
                .get(&entry.authority.station)
                .filter(|r| r.authority == entry.authority);
            if entry.phase == Attachment::Prepared {
                if target.is_none_or(|r| r.delays != entry.delays) {
                    entry.phase = Attachment::Retiring;
                }
                continue;
            }
            if let Some((tuple, receipt)) = &entry.queued {
                match receipt.applied() {
                    None => {
                        ready = false;
                        continue;
                    }
                    Some(true) => entry.delays = *tuple,
                    Some(false) if !reversing || target.is_some_and(|r| r.delays == *tuple) => {
                        entry.queued = None;
                        return Err(());
                    }
                    Some(false) => {}
                }
                entry.queued = None;
            }
            if let Some(row) = target.filter(|r| r.delays != entry.delays) {
                entry.queued = Some((row.delays, entry.control.request(row.delays).ok_or(())?));
                ready = false;
            }
        }
        Ok(ready)
    }
}

/// The unique peer wrapper owns final deregistration. Attach/stop may take a short borrow.
pub(in super::super) struct Member {
    // The original group cannot admit again until Product retires
    // every old wrapper, independently of any outbound call.
    _listener: Option<Arc<()>>,
    shared: Arc<Shared>,
    id: NonZeroU64,
}

impl Member {
    /// Publish the prepared native control only while its authority and delays still match.
    fn publish(
        shared: &Arc<Shared>,
        authority: Authority,
        delays: Delays,
        control: PlayoutControl,
        codec: Option<(&str, &str)>,
    ) -> Option<Self> {
        let mut state = shared.lock();
        if !selected_playout(&state, authority, delays) {
            return None;
        }
        if let Some((remote, codec)) = codec {
            let policy = &state.published.get(&authority.station)?.codecs;
            if !policy
                .get(remote)
                .or_else(|| policy.get(""))
                .is_some_and(|order| order.iter().any(|name| name == codec))
            {
                return None;
            }
        }
        let id = serial(&mut state.peers.next)?;
        state.peers.entries.insert(
            id,
            Entry {
                authority,
                delays,
                phase: Attachment::Prepared,
                control,
                queued: None,
            },
        );
        Some(Self {
            _listener: None,
            shared: Arc::clone(shared),
            id,
        })
    }

    pub(in super::super) fn attaching(&self) -> Option<Attach> {
        let mut state = self.shared.lock();
        let entry = state.peers.entries.get(&self.id)?;
        if !selected_playout(&state, entry.authority, entry.delays)
            || entry.phase != Attachment::Prepared
        {
            return None;
        }
        state.peers.entries.get_mut(&self.id)?.phase = Attachment::Attaching;
        Some(Attach {
            shared: self.shared.clone(),
            id: self.id,
        })
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        self.shared.lock().peers.entries.remove(&self.id);
    }
}

pub(in super::super) struct Attach {
    shared: Arc<Shared>,
    id: NonZeroU64,
}
impl Attach {
    pub(in super::super) fn completed(&self, success: bool) {
        if let Some(entry) = self.shared.lock().peers.entries.get_mut(&self.id) {
            entry.phase = if success {
                Attachment::Attached
            } else {
                Attachment::Retiring
            };
        }
    }
    pub(in super::super) fn retiring(&self) {
        self.completed(false);
    }
}

fn selected(state: &State, a: Authority) -> Option<&Row> {
    if !state.ingress || state.peers.fenced.contains(&a.station) {
        return None;
    }
    state.published.get(&a.station).filter(|r| r.authority == a)
}

fn selected_playout(state: &State, authority: Authority, delays: Delays) -> bool {
    selected(state, authority).is_some_and(|row| row.delays == delays)
}

fn wrap(
    shared: &Arc<Shared>,
    a: Authority,
    remote: &str,
    mut peer: IaxPeer,
) -> Option<Box<PeerHandle>> {
    let delays = selected(&shared.lock(), a)?.delays;
    let control = shared
        .network
        .open()
        .ok()?
        .prepare_playout(&mut peer, delays)
        .ok()?;
    let member = Member::publish(shared, a, delays, control, None)?;
    let mut handle = IaxHandle::new(peer, &a.wire.to_string(), remote);
    handle.managed = Some(member);
    Some(Box::new(PeerHandle::Iax(Asl::Native(handle))))
}

unsafe fn text<'a>(span: abi::rptadv_peer_bytes_v1) -> Option<&'a str> {
    unsafe { borrowed(span, 128) }
}
fn span(s: &str) -> abi::rptadv_peer_bytes_v1 {
    abi::rptadv_peer_bytes_v1 {
        data: s.as_ptr(),
        length: s.len(),
    }
}

pub(super) unsafe extern "C" fn originate(
    host: *mut c_void,
    id: *const abi::rptadv_asl_identity_v1,
    remote: abi::rptadv_peer_bytes_v1,
    endpoint: abi::rptadv_peer_bytes_v1,
    maximum: usize,
    current: abi::rptadv_current_v1,
    context: *mut c_void,
    out: *mut *mut c_void,
) -> i32 {
    boundary(-1, || {
        let Some(out) = (unsafe { out.as_mut() }) else {
            return -1;
        };
        *out = ptr::null_mut();
        let raw = host.cast::<StandaloneHostContext>();
        let (Some(host), Some(id), Some(remote), Some(endpoint), Some(current)) = (
            frontend(host),
            unsafe { id.as_ref() }.and_then(authority),
            unsafe { text(remote) },
            unsafe { text(endpoint) }.and_then(|s| s.parse::<SocketAddr>().ok()),
            current,
        ) else {
            return -1;
        };
        if maximum == 0
            || endpoint.port() == 0
            || remote.is_empty()
            || remote.len() > 63
            || !remote.bytes().all(|b| b.is_ascii_digit())
            || unsafe { current(context) } == 0
        {
            return -1;
        }
        let Some((codecs, delays)) = selected(&host.shared.lock(), id).map(|row| {
            (
                row.codecs
                    .get(remote)
                    .or_else(|| row.codecs.get(""))
                    .cloned(),
                row.delays,
            )
        }) else {
            return -1;
        };
        // This immutable owner, like the frontend, is installed before any
        // Product callback. A selected outbound path cannot fall back to IAX.
        if let Some(owner) = unsafe { (&*ptr::addr_of!((*raw).asl_dial)).as_ref() } {
            let Some(codecs) = codecs else {
                return -1;
            };
            let request = crate::iax::gateway::Dial {
                destination: remote,
                address: endpoint,
                jitter_ms: delays.tuple(),
                expires: rptadv_gateway_pcm::now_ns() + 7_000_000_000,
            };
            let Some(route) = owner.originate(id, codecs, request, || {
                (unsafe { current(context) != 0 })
                    && selected_playout(&host.shared.lock(), id, delays)
            }) else {
                return -1;
            };
            let caller = crate::iax::gateway::Caller {
                remote: remote.to_owned(),
                source: endpoint.ip(),
            };
            let Some(wrapper) = gateway_peer(&host.shared, id, &caller, route, None) else {
                return -1;
            };
            *out = Box::into_raw(wrapper).cast();
            return 0;
        }
        let peer = host.shared.network.open().ok().and_then(|ingress| {
            let client = ingress.client.clone();
            let local = id.wire.to_string();
            match codecs {
                Some(codecs) => client.dial_with_codecs(endpoint, &local, remote, &codecs, 4000),
                None => client.dial(endpoint, &local, remote, "", 4000),
            }
            .ok()
        });
        let Some(peer) = peer else {
            return -1;
        };
        if unsafe { current(context) } == 0 {
            return -1;
        }
        let Some(wrapper) = wrap(&host.shared, id, remote, peer) else {
            return -1;
        };
        *out = Box::into_raw(wrapper).cast();
        0
    })
}

impl GatewayAdmission {
    /// Construct a standalone gateway admission owner for the selected
    /// Product callbacks. Attach only a current station, codec and delay tuple.
    ///
    /// # Safety
    ///
    /// Drain this owner before retiring the host or its selected Product
    /// callbacks. The caller must honor the contract of [Self::new].
    pub unsafe fn managed(host: &HostServicesOwner) -> Option<Self> {
        let owner = Arc::downgrade(&host.context.asl.as_ref()?.shared);
        let table = owner.upgrade()?.lock().callbacks?;
        // SAFETY: this callback creates only wrappers for this host's table.
        unsafe {
            Self::new(&table, move |local, caller, route| {
                gateway_peer(&owner.upgrade()?, local, caller, route, None)
            })
        }
    }
}

fn gateway_peer(
    shared: &Arc<Shared>,
    local: Authority,
    caller: &crate::iax::gateway::Caller,
    mut route: crate::iax::gateway::Route,
    listener: Option<Arc<()>>,
) -> Option<Box<PeerHandle>> {
    let [minimum, initial, maximum] = route.jitter_ms;
    let mut member = Member::publish(
        shared,
        local,
        Delays::new(minimum, initial, maximum)?,
        route.playout.take()?,
        Some((&caller.remote, &route.codec)),
    )?;
    member._listener = listener;
    gateway::admitted(local, caller, route, Some(member))
}

mod admission;
pub use admission::GatewayAdmission;

struct Proof {
    table: abi::rptadv_asl_admission_v1,
    native: *mut c_void,
    local: Authority,
    remote: String,
    source: IpAddr,
}

impl Proof {
    fn capture(
        table: abi::rptadv_asl_admission_v1,
        local: Authority,
        remote: &str,
        source: &str,
    ) -> Option<Self> {
        let ip = source.parse::<IpAddr>().ok()?;
        let mut native = ptr::null_mut();
        let status = unsafe {
            table.authorize.unwrap()(&identity(local), span(remote), span(source), &mut native)
        };
        let proof = (!native.is_null()).then(|| Self {
            table,
            native,
            local,
            remote: remote.into(),
            source: ip,
        });
        proof.filter(|_| status == 0)
    }

    // SAFETY: the box must be the peer type accepted by the host that
    // supplied this table. Completion always consumes the proof. Only a
    // positive status leaves ownership of a non-null peer with its caller.
    unsafe fn complete<T>(mut self, wrapper: Box<T>) {
        let raw = Box::into_raw(wrapper);
        let token = std::mem::replace(&mut self.native, ptr::null_mut());
        if unsafe { self.table.complete.unwrap()(token, raw.cast()) } > 0 {
            unsafe {
                drop(Box::from_raw(raw));
            }
        }
    }
}

impl Drop for Proof {
    fn drop(&mut self) {
        if !self.native.is_null() {
            unsafe {
                self.table.complete.unwrap()(self.native, ptr::null_mut());
            }
        }
    }
}

pub(super) struct Admission<'a> {
    shared: &'a Arc<Shared>,
    table: abi::rptadv_asl_admission_v1,
    proof: Option<Proof>,
}

impl<'a> Admission<'a> {
    pub(super) fn new(shared: &'a Arc<Shared>, table: abi::rptadv_asl_admission_v1) -> Self {
        Self {
            shared,
            table,
            proof: None,
        }
    }

    fn complete_peer(
        &mut self,
        local: Authority,
        remote: &str,
        source: &str,
        prepare: impl FnOnce() -> Option<Box<PeerHandle>>,
    ) {
        let Some(proof) = self.proof.take() else {
            return;
        };
        if proof.local != local
            || proof.remote != remote
            || source.parse::<IpAddr>() != Ok(proof.source)
        {
            return;
        }
        let Some(wrapper) = prepare() else {
            return;
        };
        // SAFETY: wrap constructs this frontend's native PeerHandle.
        unsafe { proof.complete(wrapper) }
    }
}

// Keep the poll guard with the blocking callback until even a late
// directory answer has surrendered its proof. Closing ingress can check
// quiescence without waiting for any socket or resolver on the caller.
pub(super) fn reserve_turn(shared: &Arc<Shared>, listener: &Arc<()>) -> Option<GatewayAdmission> {
    let table = {
        let mut state = shared.lock();
        if !state.ingress
            || state.shutdown
            || state.polling
            || state.pending.is_some()
            || state.published.is_empty()
        {
            return None;
        }
        let table = state.callbacks?;
        state.polling = true;
        table
    };
    let guard = PollGuard(shared.clone());
    let listener = Arc::clone(listener);
    // SAFETY: the host waits for PollGuard to retire before unloading
    // callbacks. The output is the exact peer type for this station.
    unsafe {
        GatewayAdmission::new(&table, move |local, caller, route| {
            eligible(&guard.0, local).then_some(())?;
            gateway_peer(&guard.0, local, caller, route, Some(Arc::clone(&listener)))
        })
    }
}

pub(super) fn eligible(shared: &Arc<Shared>, local: Authority) -> bool {
    let state = shared.lock();
    state.ingress
        && !state.shutdown
        && state.pending.is_none()
        && state
            .published
            .get(&local.station)
            .is_some_and(|row| row.authority == local)
}

struct PollGuard(Arc<Shared>);
impl Drop for PollGuard {
    fn drop(&mut self) {
        self.0.lock().polling = false;
    }
}

impl Incoming for Admission<'_> {
    fn individual(
        &mut self,
        poll: impl FnOnce(&mut Self) -> Result<bool, IaxError>,
    ) -> Result<bool, IaxError> {
        {
            let mut state = self.shared.lock();
            if !state.ingress {
                return Ok(false);
            }
            state.polling = true;
        }
        let _guard = PollGuard(Arc::clone(self.shared));
        let mut scoped = Self::new(self.shared, self.table);
        poll(&mut scoped)
    }

    fn authorize(&mut self, local: Authority, remote: &str, source: &str) -> bool {
        self.proof.take();
        if selected(&self.shared.lock(), local).is_none() {
            return false;
        }
        self.proof = Proof::capture(self.table, local, remote, source);
        self.proof.is_some()
    }

    fn accept(&mut self, local: Authority, remote: &str, source: &str, peer: IaxPeer) {
        let shared = self.shared;
        self.complete_peer(local, remote, source, || wrap(shared, local, remote, peer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiated_calls_release_cancelled_and_refused_peer_ownership() {
        use std::{
            net::{Ipv4Addr, UdpSocket},
            sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering},
            time::Instant,
        };

        const CALLER: u64 = 716701;
        const RECEIVER: u64 = 716702;
        static CANCEL_ON_OFFER: AtomicBool = AtomicBool::new(true);
        static CURRENT: AtomicBool = AtomicBool::new(true);
        static ACCEPTED: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        static COMPLETED: AtomicUsize = AtomicUsize::new(0);
        static REFUSE_OFFERS: AtomicBool = AtomicBool::new(false);
        static REFUSALS: AtomicUsize = AtomicUsize::new(0);
        static CLOSE_ON_OFFER: AtomicPtr<Frontend> = AtomicPtr::new(ptr::null_mut());
        static CLOSED_WITH_ACTIVE_POLL: AtomicBool = AtomicBool::new(false);
        static CANCELLED_PROOFS: AtomicUsize = AtomicUsize::new(0);

        fn take_accepted() -> Option<Box<PeerHandle>> {
            let peer = ACCEPTED.swap(ptr::null_mut(), Ordering::AcqRel);
            // SAFETY: a successful completion transfers exactly one owned wrapper into the slot.
            (!peer.is_null()).then(|| unsafe { Box::from_raw(peer.cast::<PeerHandle>()) })
        }

        struct AcceptedCleanup;
        impl Drop for AcceptedCleanup {
            fn drop(&mut self) {
                drop(take_accepted());
            }
        }

        unsafe extern "C" fn authorize(
            identity: *const abi::rptadv_asl_identity_v1,
            remote: abi::rptadv_peer_bytes_v1,
            source: abi::rptadv_peer_bytes_v1,
            proof: *mut *mut c_void,
        ) -> i32 {
            if unsafe { (*identity).wire } != RECEIVER
                || unsafe { text(remote) } != Some("716701")
                || unsafe { text(source) } != Some("127.0.0.1")
            {
                return -1;
            }
            if REFUSE_OFFERS.load(Ordering::Acquire) {
                REFUSALS.fetch_add(1, Ordering::Release);
                return -1;
            }
            if CANCEL_ON_OFFER.swap(false, Ordering::AcqRel) {
                CURRENT.store(false, Ordering::Release);
            }
            // SAFETY: the admission callback supplies one writable proof slot.
            unsafe { proof.write(ptr::dangling_mut::<u8>().cast()) };
            let closing = CLOSE_ON_OFFER.swap(ptr::null_mut(), Ordering::AcqRel);
            // SAFETY: the host owns the frontend until the test has drained this poll.
            if let Some(frontend) = unsafe { closing.as_ref() } {
                CLOSED_WITH_ACTIVE_POLL.store(!frontend.close_ingress(), Ordering::Release);
            }
            0
        }

        unsafe extern "C" fn complete(_: *mut c_void, peer: *mut c_void) -> i32 {
            if peer.is_null() {
                CANCELLED_PROOFS.fetch_add(1, Ordering::Release);
                return 0;
            }
            // A busy recipient cannot retain a second call. The frontend keeps ownership.
            let retained = ACCEPTED
                .compare_exchange(ptr::null_mut(), peer, Ordering::AcqRel, Ordering::Acquire)
                .is_ok();
            COMPLETED.fetch_add(1, Ordering::Release);
            i32::from(!retained)
        }

        unsafe extern "C" fn current(_: *mut c_void) -> u32 {
            u32::from(CURRENT.load(Ordering::Acquire))
        }

        fn wait_for(description: &str, mut ready: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(Instant::now() < deadline, "{description}");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        let _cleanup = AcceptedCleanup;
        let reserved = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = reserved.local_addr().unwrap();
        let mut host = HostServicesOwner::new(None).unwrap();
        host.install_asl().unwrap();
        let context = host.descriptor().context;
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(authorize),
            complete: Some(complete),
        };
        let account = |wire, station, account| abi::rptadv_asl_account_v2 {
            struct_size: size_of::<abi::rptadv_asl_account_v2>() as u32,
            abi_version: 2,
            id: identity(Authority {
                station: [station; 16],
                account: [account; 16],
                wire: NonZeroU64::new(wire).unwrap(),
                port: NonZeroU16::new(address.port()).unwrap(),
                generation: NonZeroU64::MIN,
            }),
            jitter_min_ms: 20,
            jitter_initial_ms: 40,
            jitter_max_ms: 100,
            registration_interval_s: 0,
            registration_url: span(""),
            record_version: [0; 16],
            registration_credential: span(""),
            admission_changed: 0,
            jitter_authored: 0,
        };
        let rows = [account(CALLER, 1, 2), account(RECEIVER, 3, 4)];
        let policies = [CALLER, RECEIVER].map(|local_node| abi::rptadv_asl_codec_policy_v1 {
            local_node,
            remote: span(""),
            codecs: span("ulaw"),
        });
        let try_prepare = |basis, attempt, rows: &[abi::rptadv_asl_account_v2], policies: &[_]| {
            let mut token = ptr::null_mut();
            let status = unsafe {
                OPERATIONS.prepare_with_codecs.unwrap()(
                    context,
                    basis,
                    attempt,
                    rows.as_ptr(),
                    rows.len(),
                    &admission,
                    policies.as_ptr(),
                    policies.len(),
                    &mut token,
                )
            };
            (status, token)
        };
        let prepare = |basis, attempt, rows: &[_], policies: &[_]| {
            let (status, token) = try_prepare(basis, attempt, rows, policies);
            assert_eq!(status, 0);
            assert!(!token.is_null());
            token
        };
        let step = |token, phase| unsafe { OPERATIONS.step.unwrap()(context, token, phase) };
        let finish = |token, phases: &[u32]| {
            for &phase in phases {
                wait_for("ASL selection did not finish", || {
                    let status = step(token, phase);
                    assert!(matches!(status, 0 | 1), "phase {phase} returned {status}");
                    status == 0
                });
            }
        };
        drop(reserved);
        finish(prepare(0, 1, &rows, &policies), &[1, 2, 4]);

        // Conflicting selections must leave the same committed accounts dialable.
        let refused = (-1, ptr::null_mut());
        assert_eq!(try_prepare(0, 2, &rows, &policies), refused);
        assert_eq!(try_prepare(1, 1, &rows, &policies), refused);
        let duplicate_station = [account(CALLER, 1, 2), account(RECEIVER, 1, 4)];
        let duplicate_node = [account(CALLER, 1, 2), account(CALLER, 3, 4)];
        assert_eq!(try_prepare(1, 2, &duplicate_station, &[]), refused);
        assert_eq!(try_prepare(1, 2, &duplicate_node, &[]), refused);
        assert_eq!(try_prepare(1, 2, &rows[..1], &policies), refused);

        // An aggregate abort can reverse a dormant selection before it touches listeners.
        let dormant = prepare(1, 2, &rows, &policies);
        assert_eq!(try_prepare(1, 3, &rows, &policies), refused);
        finish(dormant, &[3, 4]);
        host.open_asl();
        let endpoint = address.to_string();
        // Invalid outbound descriptors are refused before asking whether to start a dial.
        unsafe extern "C" fn observe_currency(raw: *mut c_void) -> u32 {
            // SAFETY: This fixture lends its counter through the synchronous originate call.
            unsafe { &*raw.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
            0
        }
        let currency = AtomicUsize::new(0);
        let attempt = |remote: &str, destination: &str, maximum, current, out| unsafe {
            originate(
                context,
                &rows[0].id,
                span(remote),
                span(destination),
                maximum,
                current,
                ptr::from_ref(&currency).cast_mut().cast(),
                out,
            )
        };
        let mut result = ptr::dangling_mut();
        assert_eq!(attempt("716702", &endpoint, 960, None, &mut result), -1);
        assert!(result.is_null());
        assert_eq!(
            attempt(
                "716702",
                &endpoint,
                960,
                Some(observe_currency),
                ptr::null_mut()
            ),
            -1
        );
        let too_long = "7".repeat(64);
        for (remote, destination, maximum) in [
            ("716702", endpoint.as_str(), 0),
            ("716702", "127.0.0.1:0", 960),
            ("", endpoint.as_str(), 960),
            (too_long.as_str(), endpoint.as_str(), 960),
            ("desk", endpoint.as_str(), 960),
        ] {
            result = ptr::dangling_mut();
            assert_eq!(
                attempt(
                    remote,
                    destination,
                    maximum,
                    Some(observe_currency),
                    &mut result
                ),
                -1
            );
            assert!(result.is_null());
        }
        assert_eq!(currency.load(Ordering::Relaxed), 0);
        assert_eq!(
            attempt(
                "716702",
                &endpoint,
                960,
                Some(observe_currency),
                &mut result
            ),
            -1
        );
        assert_eq!(currency.load(Ordering::Relaxed), 1);
        assert!(result.is_null());
        let dial = |caller: &abi::rptadv_asl_identity_v1| {
            let mut peer = ptr::null_mut();
            let status = unsafe {
                originate(
                    context,
                    caller,
                    span("716702"),
                    span(&endpoint),
                    960,
                    Some(current),
                    ptr::null_mut(),
                    &mut peer,
                )
            };
            // SAFETY: a non-null result transfers the unique outgoing wrapper.
            let owned =
                (!peer.is_null()).then(|| unsafe { Box::from_raw(peer.cast::<PeerHandle>()) });
            (status, owned)
        };
        let completed = |count| {
            wait_for("recipient did not complete the call", || {
                COMPLETED.load(Ordering::Acquire) == count
            });
        };
        CURRENT.store(false, Ordering::Release);
        let (status, cancelled) = dial(&rows[0].id);
        assert!(status == -1 && cancelled.is_none());
        assert_eq!(COMPLETED.load(Ordering::Acquire), 0);
        CURRENT.store(true, Ordering::Release);

        let (status, outgoing) = dial(&rows[0].id);
        assert!(status == -1 && outgoing.is_none());
        completed(1);
        drop(take_accepted().unwrap());

        CURRENT.store(true, Ordering::Release);
        let (status, outgoing) = dial(&rows[0].id);
        assert_eq!(status, 0);
        let outgoing = outgoing.unwrap();
        completed(2);

        // Call setup may observe the busy recipient before or after reaching the wire.
        // In either case the declined inbound wrapper must be destroyed by the frontend.
        drop(dial(&rows[0].id).1);
        completed(3);
        let frontend = host.context.asl.as_ref().unwrap();
        let shared = &frontend.shared;
        wait_for("declined peer remained registered", || {
            shared.lock().peers.entries.len() == 2
        });
        let incoming = take_accepted().unwrap();
        for peer in [&outgoing, &incoming] {
            let PeerHandle::Iax(Asl::Native(handle)) = peer.as_ref() else {
                panic!("expected the negotiated IAX peer");
            };
            assert_eq!(handle.peer.codec().as_deref(), Some("ulaw"));
            assert_eq!(handle.peer.sample_rate_hz(), 8_000);
            let read_codec = OPERATIONS.peer_codec.unwrap();
            let raw = ptr::from_ref(peer.as_ref()).cast();
            let mut selector = [b'X'; 8];
            // SAFETY: Omitting the selector storage cannot copy any codec bytes.
            assert_eq!(unsafe { read_codec(raw, ptr::null_mut(), 0) }, 0);
            // SAFETY: The peer remains owned and the advertised output fits the slice.
            assert_eq!(unsafe { read_codec(raw, selector.as_mut_ptr(), 3) }, 0);
            assert_eq!(&selector, b"XXXXXXXX");
            assert_eq!(
                unsafe { read_codec(raw, selector.as_mut_ptr(), selector.len()) },
                4
            );
            assert_eq!(&selector, b"ulawXXXX");
        }

        let PeerHandle::Iax(Asl::Native(handle)) = outgoing.as_ref() else {
            panic!("expected the outgoing IAX peer");
        };
        let attaching = handle.managed.as_ref().unwrap().attaching().unwrap();
        let mut changed = [account(CALLER, 1, 2), account(RECEIVER, 3, 4)];
        changed[0].jitter_initial_ms = 60;
        changed[0].jitter_authored = 1;
        let update = prepare(1, 3, &changed, &policies);
        for phase in [1, 3] {
            assert_eq!(step(update, phase), 1);
            wait_for("the change did not wait for the attaching peer", || {
                shared.lock().pending.as_ref().and_then(|p| p.reply) == Some((phase, 1))
            });
            let state = shared.lock();
            assert_eq!(state.committed, NonZeroU64::new(1));
            assert_eq!(
                state.published[&rows[0].id.station_uuid].delays,
                Delays::new(20, 40, 100).unwrap()
            );
        }
        attaching.completed(false);
        drop(outgoing);
        drop(incoming);
        // The owner can repeat reverse while another participant is still finishing.
        finish(update, &[3, 3, 4]);
        assert_eq!(shared.lock().committed, NonZeroU64::new(1));

        // Leave the caller's offer to the native default. The receiver still selects PCMU.
        let receiver_only = &policies[1..];
        finish(prepare(1, 4, &rows, receiver_only), &[1, 2, 4]);
        let (status, outgoing) = dial(&rows[0].id);
        assert_eq!(status, 0);
        let mut outgoing = outgoing.unwrap();
        completed(4);
        let incoming = take_accepted().unwrap();
        for peer in [&outgoing, &incoming] {
            let PeerHandle::Iax(Asl::Native(handle)) = peer.as_ref() else {
                panic!("expected the negotiated IAX peer");
            };
            assert_eq!(handle.peer.codec().as_deref(), Some("ulaw"));
        }

        // Publish withdrawal first, while the managed caller's unique wrapper remains live.
        let withdraw = prepare(4, 5, &rows[1..], receiver_only);
        finish(withdraw, &[1, 2]);
        assert_eq!(step(withdraw, 4), 1);
        wait_for("finish did not wait for the withdrawn wrapper", || {
            shared.lock().pending.as_ref().and_then(|p| p.reply) == Some((4, 1))
        });
        assert_eq!(shared.lock().committed, NonZeroU64::new(4));

        unsafe extern "C" fn unused_step(_: *mut c_void) -> i32 {
            0
        }
        let table = host.descriptor();
        let mut token = ptr::null_mut();
        // SAFETY: the unique peer and callback remain live through any resulting registration.
        let attached = unsafe {
            table.peer_step_attach.unwrap()(
                context,
                ptr::from_mut(outgoing.as_mut()).cast(),
                Some(unused_step),
                ptr::null_mut(),
                &mut token,
            )
        };
        let rejected = token.is_null();
        if !rejected {
            // SAFETY: this unexpected registration still belongs to this test.
            unsafe {
                table.peer_step_stop.unwrap()(context, token);
                table.peer_step_detach.unwrap()(context, token);
            }
        }
        assert_eq!((attached, rejected), (-1, true));
        drop(outgoing);

        finish(withdraw, &[4]);
        {
            let state = shared.lock();
            assert_eq!(state.committed, NonZeroU64::new(5));
            assert_eq!(state.peers.entries.len(), 1);
            let survivor = state.peers.entries.values().next().unwrap();
            assert_eq!(survivor.authority.wire.get(), RECEIVER);
        }
        drop(incoming);

        let mut reopened = [account(CALLER, 1, 2), account(RECEIVER, 3, 4)];
        reopened[0].id.generation = 2;
        finish(prepare(5, 6, &reopened, receiver_only), &[1, 2, 4]);
        let (status, retired) = dial(&rows[0].id);
        assert!(status == -1 && retired.is_none());
        let (status, recovered) = dial(&reopened[0].id);
        assert_eq!(status, 0);
        let mut recovered = recovered.unwrap();
        completed(5);
        let exercise_attachment = |peer: &mut PeerHandle, preused: bool| {
            let (id, raw) = {
                let PeerHandle::Iax(Asl::Native(handle)) = &*peer else {
                    panic!("expected negotiated IAX peer");
                };
                (
                    handle.managed.as_ref().unwrap().id,
                    handle.peer.raw_handle(),
                )
            };
            if preused {
                // The released provider permits one async attachment per native peer.
                // Fully detach its first registration before presenting it to the host.
                let executor = &host.context.selected_ingress().unwrap().executor;
                unsafe {
                    let first = executor.attach(raw, unused_step, ptr::null_mut()).unwrap();
                    executor.stop(first);
                    executor.detach(first);
                }
            }
            let phase = || {
                shared
                    .lock()
                    .peers
                    .entries
                    .get(&id)
                    .map(|entry| entry.phase)
            };
            assert!(phase() == Some(Attachment::Prepared));
            let mut registration = ptr::null_mut();
            // SAFETY: The wrapper outlives detach. This callback borrows no peer or context.
            let status = unsafe {
                table.peer_step_attach.unwrap()(
                    context,
                    ptr::from_mut(peer).cast(),
                    Some(unused_step),
                    ptr::null_mut(),
                    &mut registration,
                )
            };
            let after_attach = phase();
            if !registration.is_null() {
                unsafe {
                    table.peer_step_stop.unwrap()(context, registration);
                    table.peer_step_detach.unwrap()(context, registration);
                }
            }
            assert_eq!(
                (status, registration.is_null()),
                if preused { (-1, true) } else { (0, false) }
            );
            assert!(
                after_attach
                    == Some(if preused {
                        Attachment::Retiring
                    } else {
                        Attachment::Attached
                    })
            );
            assert!(phase() == Some(Attachment::Retiring));
        };
        exercise_attachment(recovered.as_mut(), true);
        drop(take_accepted().unwrap());
        drop(recovered);

        let cancelled = CANCELLED_PROOFS.load(Ordering::Acquire);
        REFUSE_OFFERS.store(true, Ordering::Release);
        let (status, refused) = dial(&reopened[0].id);
        REFUSE_OFFERS.store(false, Ordering::Release);
        assert!(status == -1 && refused.is_none());
        assert!(REFUSALS.load(Ordering::Acquire) > 0);
        assert_eq!(CANCELLED_PROOFS.load(Ordering::Acquire), cancelled);

        // Stop accepting new peers while this native poll still owns a Product receipt.
        CLOSE_ON_OFFER.store(ptr::from_ref(frontend).cast_mut(), Ordering::Release);
        let (status, retired) = dial(&reopened[0].id);
        assert!(status == -1 && retired.is_none());
        wait_for("shutdown did not drain the accepted offer", || {
            CANCELLED_PROOFS.load(Ordering::Acquire) > cancelled && host.asl_quiescent()
        });
        assert!(CLOSED_WITH_ACTIVE_POLL.load(Ordering::Acquire));
        assert_eq!(CANCELLED_PROOFS.load(Ordering::Acquire), cancelled + 1);
        assert_eq!(COMPLETED.load(Ordering::Acquire), 5);
        assert!(take_accepted().is_none());
        assert!(shared.lock().peers.entries.is_empty());

        host.open_asl();
        let (status, outgoing) = dial(&reopened[0].id);
        assert_eq!(status, 0);
        let mut outgoing = outgoing.unwrap();
        completed(6);
        exercise_attachment(outgoing.as_mut(), false);
        drop(take_accepted().unwrap());
        drop(outgoing);

        // Replay the stop boundary with the same published generation and callbacks.
        // This listener is stepped here, so close occurs inside its individual poll.
        let listener = Frontend {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    published: shared.lock().published.clone(),
                    ..State::default()
                }),
                wake: Condvar::new(),
                network: host.network_access(),
            }),
            thread: None,
        };
        let receiver = authority(&reopened[1].id).unwrap();
        let mut incoming = Admission::new(&listener.shared, admission);
        let cancelled = CANCELLED_PROOFS.load(Ordering::Acquire);
        listener.open_ingress();
        assert!(
            incoming
                .individual(|poll| {
                    assert!(
                        !listener.close_ingress(),
                        "the current poll still owns the listener"
                    );
                    assert!(!poll.authorize(receiver, "716701", "127.0.0.1"));
                    Ok(true)
                })
                .unwrap()
        );
        assert!(listener.close_ingress());
        assert_eq!(CANCELLED_PROOFS.load(Ordering::Acquire), cancelled);
        listener.open_ingress();
        assert!(
            incoming
                .individual(|poll| { Ok(poll.authorize(receiver, "716701", "127.0.0.1")) })
                .unwrap()
        );
        assert_eq!(CANCELLED_PROOFS.load(Ordering::Acquire), cancelled + 1);
        let caller = authority(&reopened[0].id).unwrap();
        assert!(!incoming.authorize(receiver, "716701", "localhost"));
        for (index, (local, remote, source)) in [
            (caller, "716701", "127.0.0.1"),
            (receiver, "716702", "127.0.0.1"),
            (receiver, "716701", "127.0.0.2"),
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                incoming
                    .individual(|poll| {
                        assert!(poll.authorize(receiver, "716701", "127.0.0.1"));
                        poll.complete_peer(local, remote, source, || {
                            panic!("a different offer cannot claim this peer")
                        });
                        poll.complete_peer(receiver, "716701", "127.0.0.1", || {
                            panic!("a cancelled offer cannot be claimed again")
                        });
                        Ok(true)
                    })
                    .unwrap()
            );
            assert_eq!(
                CANCELLED_PROOFS.load(Ordering::Acquire),
                cancelled + 2 + index
            );
        }
        assert!(listener.close_ingress());

        // Media setup runs outside the publication lock. A completed delay-only
        // change may keep this same authority while superseding its private control.
        unsafe extern "C" fn set_delays(_: *mut c_void, _: u32, _: u32, _: u32) -> i32 {
            0
        }
        let old = shared.lock().published[&receiver.station].delays;
        let (_old_owner, old_control) = crate::iax::playout::Owner::new(set_delays);
        let mut retuned = reopened;
        retuned[1].jitter_authored = 1;
        retuned[1].jitter_min_ms = 20;
        retuned[1].jitter_initial_ms = 60;
        retuned[1].jitter_max_ms = 100;
        finish(prepare(6, 7, &retuned, receiver_only), &[1, 2, 4]);
        let current = shared.lock().published[&receiver.station].delays;
        assert_eq!(current, Delays::new(20, 60, 100).unwrap());
        assert_ne!(current, old);
        assert!(Member::publish(shared, receiver, old, old_control, None).is_none());
        assert!(shared.lock().peers.entries.is_empty());
        let (_owner, control) = crate::iax::playout::Owner::new(set_delays);
        let member = Member::publish(shared, receiver, current, control, None).unwrap();
        let attached = member.attaching().unwrap();
        attached.completed(true);
        drop(member);
        finish(prepare(7, 8, &[], &[]), &[1, 2, 4]);
        let (status, retired) = dial(&retuned[0].id);
        assert!(status == -1 && retired.is_none());
        assert!(host.join_asl());
        drop(UdpSocket::bind(address).unwrap());
    }

    #[test]
    fn an_attached_peer_keeps_its_last_accepted_playout_delay_on_refusal() {
        unsafe extern "C" fn set_delays(_: *mut c_void, _: u32, initial: u32, _: u32) -> i32 {
            if initial == 70 { -1 } else { 0 }
        }

        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            wire: NonZeroU64::new(716701).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
            generation: NonZeroU64::MIN,
        };
        let initial = Delays::new(20, 40, 100).unwrap();
        let accepted = Delays::new(20, 50, 100).unwrap();
        let rejected = Delays::new(20, 70, 100).unwrap();
        let rows = |delays| {
            Rows::from([(
                authority.station,
                Row {
                    authority,
                    delays,
                    codecs: PeerCodecOrders::new(),
                    registration: None,
                    worker: None,
                },
            )])
        };
        let (owner, control) = crate::iax::playout::Owner::new(set_delays);
        let step = || {
            // SAFETY: the fixture setter does not access the opaque peer pointer.
            unsafe { owner.step(ptr::null_mut()) }
        };
        let id = NonZeroU64::MIN;
        let mut registry = PeerRegistry::default();
        registry.entries.insert(
            id,
            Entry {
                authority,
                delays: initial,
                phase: Attachment::Attached,
                control,
                queued: None,
            },
        );
        registry.fence(&BTreeSet::from([authority.station]));

        assert_eq!(registry.adjust(&rows(accepted), false), Ok(false));
        assert_eq!(registry.adjust(&rows(accepted), false), Ok(false));
        assert_eq!(registry.entries[&id].delays, initial);
        step();
        assert_eq!(registry.adjust(&rows(accepted), false), Ok(true));
        assert_eq!(registry.entries[&id].delays, accepted);

        for (reversing, target, expected) in [
            (false, rejected, Err(())),
            (true, rejected, Err(())),
            (true, accepted, Ok(true)),
        ] {
            assert_eq!(registry.adjust(&rows(rejected), false), Ok(false));
            step();
            assert_eq!(registry.adjust(&rows(target), reversing), expected);
            assert_eq!(registry.entries[&id].delays, accepted);
            assert!(registry.entries[&id].queued.is_none());
        }
    }

    #[test]
    fn peer_update_waits_for_an_in_flight_attach_and_retired_wrapper_destruction() {
        unsafe extern "C" fn setter(_: *mut c_void, _: u32, _: u32, _: u32) -> i32 {
            0
        }
        let host = HostServicesOwner::new(None).unwrap();
        let shared = Arc::new(Shared {
            state: Default::default(),
            wake: Condvar::new(),
            network: host.network_access(),
        });
        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            wire: NonZeroU64::new(716701).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
            generation: NonZeroU64::MIN,
        };
        let delays = Delays::new(20, 40, 100).unwrap();
        let selected = Rows::from([(
            authority.station,
            Row {
                authority,
                delays,
                codecs: PeerCodecOrders::new(),
                registration: None,
                worker: None,
            },
        )]);
        let (media_owner, control) = crate::iax::playout::Owner::new(setter);
        let (_prepared_owner, prepared_control) = crate::iax::playout::Owner::new(setter);
        let id = NonZeroU64::MIN;
        let member = Member {
            _listener: None,
            id,
            shared: shared.clone(),
        };
        let prepared = Member {
            _listener: None,
            id: NonZeroU64::new(2).unwrap(),
            shared: shared.clone(),
        };
        {
            let mut state = shared.lock();
            state.published = selected.clone();
            state.ingress = true;
            for (peer, control) in [(id, control), (prepared.id, prepared_control)] {
                state.peers.entries.insert(
                    peer,
                    Entry {
                        authority,
                        delays,
                        phase: Attachment::Prepared,
                        control,
                        queued: None,
                    },
                );
            }
        }
        let registration = member.attaching().unwrap();
        assert!(member.attaching().is_none());
        let mut adjusted = selected.clone();
        adjusted.get_mut(&authority.station).unwrap().delays = Delays::new(20, 50, 100).unwrap();
        {
            let mut state = shared.lock();
            state.peers.fence(&BTreeSet::from([authority.station]));
            assert_eq!(state.peers.adjust(&selected, false), Ok(false));
            assert!(state.peers.entries[&prepared.id].phase == Attachment::Prepared);
            assert_eq!(state.peers.adjust(&adjusted, false), Ok(false));
            assert!(state.peers.entries[&prepared.id].phase == Attachment::Retiring);
            assert!(!state.peers.drained(&adjusted));
        }
        drop(prepared);
        registration.completed(true);
        assert_eq!(shared.lock().peers.adjust(&selected, true), Ok(true));
        assert!(
            shared.lock().peers.drained(&selected),
            "a permitted retained peer may keep carrying audio"
        );
        registration.retiring();
        assert_eq!(shared.lock().peers.adjust(&selected, true), Ok(true));
        assert!(
            !shared.lock().peers.drained(&selected),
            "the same authority is selected but the ACL-retired wrapper is still owned"
        );
        drop(media_owner);
        drop(member);
        assert!(shared.lock().peers.drained(&selected));
        registration.retiring();
        assert!(shared.lock().peers.entries.is_empty());
    }
}

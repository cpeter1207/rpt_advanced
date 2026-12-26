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
    route: Option<(String, String)>,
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
        route: Option<(&str, &str)>,
    ) -> Option<Self> {
        let mut state = shared.lock();
        if !selected_playout(&state, authority, delays) {
            return None;
        }
        if route.is_some_and(|(remote, codec)| !codec_selected(&state, authority, remote, codec)) {
            return None;
        }
        let id = serial(&mut state.peers.next)?;
        state.peers.entries.insert(
            id,
            Entry {
                authority,
                delays,
                route: route.map(|(remote, codec)| (remote.to_owned(), codec.to_owned())),
                phase: Attachment::Prepared,
                control,
                queued: None,
            },
        );
        Some(Self {
            shared: Arc::clone(shared),
            id,
        })
    }

    pub(in super::super) fn attaching(&self) -> Option<Attach> {
        let mut state = self.shared.lock();
        let entry = state.peers.entries.get(&self.id)?;
        if !selected_playout(&state, entry.authority, entry.delays)
            || entry.route.as_ref().is_some_and(|(remote, codec)| {
                !codec_selected(&state, entry.authority, remote, codec)
            })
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

fn codec_selected(state: &State, authority: Authority, remote: &str, codec: &str) -> bool {
    selected(state, authority).is_some_and(|row| {
        let policy = &row.codecs;
        policy
            .get(remote)
            .or_else(|| policy.get(""))
            .is_some_and(|order| order.iter().any(|name| name == codec))
    })
}

fn selected_playout(state: &State, authority: Authority, delays: Delays) -> bool {
    selected(state, authority).is_some_and(|row| row.delays == delays)
}

pub(super) fn publish_gateway(
    shared: &Arc<Shared>,
    authority: Authority,
    remote: String,
    delays: Delays,
    sdk: gateway_pcm::Sdk,
    lease: crate::iax::gateway_outbound::LeaseMedia,
) -> Option<Box<PeerHandle>> {
    let crate::iax::gateway_outbound::LeaseMedia {
        media,
        control,
        stop,
    } = lease;
    if media.endpoint.is_nil() {
        return None;
    }
    let member = Member::publish(
        shared,
        authority,
        delays,
        control,
        Some((&remote, &media.codec)),
    )?;
    gateway_peer(sdk, media, authority.wire.to_string(), remote, stop, member)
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

/// Managed AllStarLink C originate. No generic IAX selection or switchback.
pub(super) unsafe extern "C" fn originate_gateway(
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
        let (Some(frontend), Some(id), Some(remote), Some(endpoint), Some(current)) = (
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
        {
            return -1;
        }
        // Installed before Product starts. Only this managed provider callback
        // can see the dial owner; a missing owner is terminal, never generic IAX.
        let Some(manager) = (unsafe {
            (&*ptr::addr_of!((*host.cast::<StandaloneHostContext>()).asl_outbound)).as_ref()
        }) else {
            return -1;
        };
        let scope = |state: &State| -> Option<(Delays, Arc<[String]>)> {
            let row = selected(state, id)?;
            let codecs = row
                .codecs
                .get(remote)
                .or_else(|| row.codecs.get(""))?
                .clone();
            Some((row.delays, codecs))
        };
        let Some((delays, codecs)) = scope(&frontend.shared.lock()) else {
            return -1;
        };
        let checked = || {
            (unsafe { current(context) }) != 0
                && scope(&frontend.shared.lock())
                    .is_some_and(|(now, order)| (now, order.as_ref()) == (delays, codecs.as_ref()))
        };
        let authority = rptadv_peer_support::allstarlink::Authority {
            station: id.station,
            account: id.account,
            generation: id.generation,
            wire: id.wire,
            port: id.port,
        };
        let Some(returned) = manager.originate(
            authority,
            remote,
            endpoint,
            delays.tuple(),
            codecs.clone(),
            checked,
        ) else {
            return -1;
        };
        #[cfg(test)]
        CLOSE_BEFORE_PUBLICATION.with(|close| {
            if close.replace(false) {
                std::thread::scope(|scope| {
                    scope.spawn(|| frontend.close_ingress()).join().unwrap();
                });
            }
        });
        let Some(peer) = publish_gateway(
            &frontend.shared,
            id,
            remote.to_owned(),
            delays,
            manager.sdk().clone(),
            returned,
        ) else {
            return -1;
        };
        *out = Box::into_raw(peer).cast();
        0
    })
}
struct Proof {
    table: abi::rptadv_asl_admission_v1,
    native: *mut c_void,
    local: Authority,
    remote: String,
    source: IpAddr,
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

    /// Run this offer and its opaque Product proof on the ordered group
    /// thread. The lifetime of the backend lease is separate from the proof.
    pub(super) async fn approve_grouped(
        &mut self,
        sdk: &gateway_pcm::Sdk,
        executor: &crate::iax::gateway_inbound_lease::LeaseExecutor,
        offer: rptadv_peer_support::allstarlink::group::InboundOffer,
        edits: tokio::sync::mpsc::Sender<crate::iax::gateway_inbound_lease::OrderedEdit>,
    ) -> std::io::Result<(
        rptadv_peer_support::allstarlink::group::Listener,
        Option<crate::iax::gateway_inbound_lease::GroupLease>,
    )> {
        use crate::iax::{gateway_inbound, gateway_inbound_lease::Pending};
        let caller = offer.caller();
        let a = caller.authority;
        let local = Authority {
            station: a.station,
            account: a.account,
            generation: a.generation,
            wire: a.wire,
            port: a.port,
        };
        let remote = caller.remote.clone();
        let source = caller.source.to_string();
        let scope = |state: &State| -> Option<(Delays, Arc<[String]>)> {
            let row = selected(state, local)?;
            Some((
                row.delays,
                row.codecs
                    .get(&remote)
                    .or_else(|| row.codecs.get(""))?
                    .clone(),
            ))
        };
        let exact = scope(&self.shared.lock());
        let Some((delays, codecs)) = exact.filter(|_| self.authorize(local, &remote, &source))
        else {
            self.proof.take();
            return offer.deny().await.map(|listener| (listener, None));
        };
        let still_selected = || {
            scope(&self.shared.lock())
                .is_some_and(|(now, order)| (now, order.as_ref()) == (delays, codecs.as_ref()))
        };
        let result = gateway_inbound::attach(sdk, offer, still_selected).await;
        let (listener, prepared) = match result {
            Ok(result) => result,
            Err(error) => {
                self.proof.take();
                return Err(error);
            }
        };
        let Some((lease, pending, reservation)) = prepared
            .and_then(|prepared| Pending::stage(sdk.clone(), prepared).ok())
            .and_then(|(lease, pending)| {
                executor.reserve().ok().map(|ready| (lease, pending, ready))
            })
        else {
            self.proof.take();
            return Ok((listener, None));
        };
        let shared = self.shared;
        let accepted = self.complete_peer(local, &remote, &source, || {
            publish_gateway(shared, local, remote.clone(), delays, sdk.clone(), lease)
        });
        Ok((
            listener,
            accepted.then(|| pending.start(reservation, edits)),
        ))
    }

    fn complete_peer(
        &mut self,
        local: Authority,
        remote: &str,
        source: &str,
        prepare: impl FnOnce() -> Option<Box<PeerHandle>>,
    ) -> bool {
        let Some(mut proof) = self.proof.take() else {
            return false;
        };
        if proof.local != local
            || proof.remote != remote
            || source.parse::<IpAddr>() != Ok(proof.source)
        {
            return false;
        }
        let Some(wrapper) = prepare() else {
            return false;
        };
        let raw = Box::into_raw(wrapper);
        let token = std::mem::replace(&mut proof.native, ptr::null_mut());
        if unsafe { self.table.complete.unwrap()(token, raw.cast()) } > 0 {
            unsafe {
                drop(Box::from_raw(raw));
            }
            return false;
        }
        true
    }
}

impl Admission<'_> {
    fn authorize(&mut self, local: Authority, remote: &str, source: &str) -> bool {
        self.proof.take();
        let Ok(ip) = source.parse::<IpAddr>() else {
            return false;
        };
        if selected(&self.shared.lock(), local).is_none() {
            return false;
        }
        let mut native = ptr::null_mut();
        let status = unsafe {
            self.table.authorize.unwrap()(&identity(local), span(remote), span(source), &mut native)
        };
        let proof = (!native.is_null()).then(|| Proof {
            table: self.table,
            native,
            local,
            remote: remote.into(),
            source: ip,
        });
        if status == 0 {
            self.proof = proof;
        }
        self.proof.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incoming_attach_loss_retires_exact_proof_without_publishing_peer() {
        check_incoming_refusal(grouped_fixture::Attachment::CloseBeforeAttachReceipt, 1);
    }

    #[test]
    fn early_worker_refusal_retires_each_proof_without_rejoining_listener() {
        check_incoming_refusal(grouped_fixture::Attachment::RefuseBeforeMedia, 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn native_media_offer_emfile_retires_confirmed_inbound_proof() {
        const CHILD: &str = "RPTADV_TEST_ASL_MEDIA_OFFER_FD_CHILD";
        const NAME: &str = "host_services::managed_asl::peers::tests::native_media_offer_emfile_retires_confirmed_inbound_proof";
        if std::env::var_os(CHILD).is_none() {
            let child = std::process::Command::new("/bin/sh")
                .args(["-c", "ulimit -n 96; exec \"$@\"", "sh"])
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(child.status.success(), "{child:?}");
            let stdout = String::from_utf8(child.stdout).unwrap();
            assert!(stdout.contains("ACTUAL_ASL_MEDIA_OFFER_EMFILE_PASS"));
            assert!(stdout.contains("test result: ok. 1 passed; 0 failed"));
            print!("{stdout}");
        } else {
            check_incoming_refusal(grouped_fixture::Attachment::MediaOfferResourceFailure, 1);
        }
    }

    fn check_incoming_refusal(attachment: grouped_fixture::Attachment, count: usize) {
        use crate::host_services::managed_asl::grouped_fixture::{Fixture, Offer};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;
        use uuid::Uuid;
        static CANCELLED: AtomicUsize = AtomicUsize::new(0);
        static COMPLETED: AtomicUsize = AtomicUsize::new(0);
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        CANCELLED.store(0, Ordering::Release);
        COMPLETED.store(0, Ordering::Release);

        unsafe extern "C" fn authorize(
            id: *const abi::rptadv_asl_identity_v1,
            remote: abi::rptadv_peer_bytes_v1,
            source: abi::rptadv_peer_bytes_v1,
            proof: *mut *mut c_void,
        ) -> i32 {
            if unsafe { (*id).wire } != 716702
                || unsafe { text(remote) } != Some("716701")
                || unsafe { text(source) } != Some("127.0.0.1")
            {
                return -1;
            }
            unsafe { proof.write(ptr::dangling_mut::<u8>().cast()) };
            0
        }
        unsafe extern "C" fn complete(_: *mut c_void, peer: *mut c_void) -> i32 {
            if peer.is_null() {
                CANCELLED.fetch_add(1, Ordering::Release);
                0
            } else {
                COMPLETED.fetch_add(1, Ordering::Release);
                1
            }
        }
        fn wait(mut ready: impl FnMut() -> bool) {
            let until = Instant::now() + Duration::from_secs(6);
            while !ready() {
                assert!(Instant::now() < until, "incoming attach did not retire");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let fixture = Fixture::start();
        let mut host = HostServicesOwner::new(None).unwrap();
        fixture.install(&mut host);
        let local = Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::MIN,
            wire: NonZeroU64::new(716702).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
        };
        let row = abi::rptadv_asl_account_v2 {
            struct_size: size_of::<abi::rptadv_asl_account_v2>() as u32,
            abi_version: 2,
            id: identity(local),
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
        let policy = abi::rptadv_asl_codec_policy_v1 {
            local_node: local.wire.get(),
            remote: span(""),
            codecs: span("ulaw"),
        };
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(authorize),
            complete: Some(complete),
        };
        let context = host.descriptor().context;
        let mut token = ptr::null_mut();
        assert_eq!(
            unsafe {
                OPERATIONS.prepare_with_codecs.unwrap()(
                    context, 0, 1, &row, 1, &admission, &policy, 1, &mut token,
                )
            },
            0
        );
        for phase in [1, 2, 4] {
            wait(|| {
                let result = unsafe { OPERATIONS.step.unwrap()(context, token, phase) };
                assert!(matches!(result, 0 | 1));
                result == 0
            });
        }
        host.open_asl();
        let resource_failure = matches!(
            attachment,
            grouped_fixture::Attachment::MediaOfferResourceFailure
        );
        let mut held = Vec::new();
        if resource_failure {
            loop {
                match std::fs::File::open("/dev/null") {
                    Ok(file) => {
                        held.push(file);
                        assert!(held.len() < 96);
                    }
                    Err(error) => {
                        assert_eq!(error.raw_os_error(), Some(24));
                        break;
                    }
                }
            }
        }
        for expected in 1..=count {
            fixture
                .offers
                .send(Offer {
                    port: Uuid::from_bytes(local.station),
                    attachment,
                })
                .unwrap();
            wait(|| CANCELLED.load(Ordering::Acquire) == expected);
        }
        if resource_failure {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let event = fixture
                    .observed
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
                if let Some(closed) = event.get("allocation_failure_parent_closed") {
                    assert_eq!(closed, &serde_json::json!(true));
                    break;
                }
            }
        }
        drop(held);
        if count == 2 {
            let decisions: Vec<_> = fixture
                .observed
                .try_iter()
                .filter(|value| value["state"] == "allow")
                .collect();
            assert_eq!(decisions.len(), 2);
            assert_eq!(decisions[0]["grant"], decisions[1]["grant"]);
            assert_ne!(decisions[0]["sequence"], decisions[1]["sequence"]);
        }
        assert_eq!(COMPLETED.load(Ordering::Acquire), 0);
        assert!(
            host.context
                .asl
                .as_ref()
                .unwrap()
                .shared
                .lock()
                .peers
                .entries
                .is_empty()
        );
        wait(|| host.asl_quiescent());
        assert!(host.join_asl());
        if resource_failure {
            println!("ACTUAL_ASL_MEDIA_OFFER_EMFILE_PASS");
        }
    }

    #[test]
    fn actual_grouped_owner_scopes_proof_refusal_and_reloads_one_live_lease() {
        check_live_grouped_owner(false);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn native_gateway_clock_thread_start_failure_retires_prepared_peer() {
        const CHILD: &str = "RPTADV_TEST_GATEWAY_CLOCK_RESOURCE_CHILD";
        const NAME: &str = "host_services::managed_asl::peers::tests::native_gateway_clock_thread_start_failure_retires_prepared_peer";
        if std::env::var_os(CHILD).is_none() {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(child.status.success(), "{child:?}");
            let stdout = String::from_utf8(child.stdout).unwrap();
            assert!(stdout.contains("ACTUAL_GATEWAY_CLOCK_THREAD_RESOURCE_PASS"));
            assert!(stdout.contains("test result: ok. 1 passed; 0 failed"));
            print!("{stdout}");
        } else {
            check_live_grouped_owner(true);
        }
    }

    fn check_live_grouped_owner(resource_failure: bool) {
        use crate::host_services::managed_asl::grouped_fixture::{Attachment, Fixture, Offer};
        use std::{
            sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering},
            time::Instant,
        };
        use uuid::Uuid;
        static ALLOW: AtomicBool = AtomicBool::new(false);
        static QUERIES: AtomicUsize = AtomicUsize::new(0);
        static CANCELS: AtomicUsize = AtomicUsize::new(0);
        static REJECTED: AtomicUsize = AtomicUsize::new(0);
        static READY: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _serial = SERIAL.lock().unwrap_or_else(|err| err.into_inner());
        ALLOW.store(false, Ordering::Release);
        QUERIES.store(0, Ordering::Release);
        CANCELS.store(0, Ordering::Release);
        REJECTED.store(0, Ordering::Release);
        assert!(READY.load(Ordering::Acquire).is_null());

        unsafe extern "C" fn authorize(
            id: *const abi::rptadv_asl_identity_v1,
            remote: abi::rptadv_peer_bytes_v1,
            source: abi::rptadv_peer_bytes_v1,
            proof: *mut *mut c_void,
        ) -> i32 {
            if unsafe { (*id).wire } != 716702
                || unsafe { text(remote) } != Some("716701")
                || unsafe { text(source) } != Some("127.0.0.1")
            {
                return -1;
            }
            QUERIES.fetch_add(1, Ordering::Release);
            if !ALLOW.load(Ordering::Acquire) {
                return -1;
            }
            unsafe { proof.write(ptr::dangling_mut::<u8>().cast()) };
            0
        }
        unsafe extern "C" fn complete(_: *mut c_void, peer: *mut c_void) -> i32 {
            if peer.is_null() {
                CANCELS.fetch_add(1, Ordering::Release);
                return 0;
            }
            let rejected = READY
                .compare_exchange(ptr::null_mut(), peer, Ordering::AcqRel, Ordering::Acquire)
                .is_err();
            if rejected {
                REJECTED.fetch_add(1, Ordering::Release);
            }
            i32::from(rejected)
        }
        fn waiting(description: &str, mut done: impl FnMut() -> bool) {
            let until = Instant::now() + Duration::from_secs(6);
            while !done() {
                assert!(Instant::now() < until, "{description}");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let fixture = Fixture::start();
        let mut host = HostServicesOwner::new(None).unwrap();
        fixture.install(&mut host);
        let local = Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::MIN,
            wire: NonZeroU64::new(716702).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
        };
        let mut row = abi::rptadv_asl_account_v2 {
            struct_size: size_of::<abi::rptadv_asl_account_v2>() as u32,
            abi_version: 2,
            id: identity(local),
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
        let policy = abi::rptadv_asl_codec_policy_v1 {
            local_node: local.wire.get(),
            remote: span(""),
            codecs: span("ulaw"),
        };
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(authorize),
            complete: Some(complete),
        };
        let context = host.descriptor().context;
        let prepare = |basis, attempt, row: &abi::rptadv_asl_account_v2| {
            let mut token = ptr::null_mut();
            assert_eq!(
                unsafe {
                    OPERATIONS.prepare_with_codecs.unwrap()(
                        context, basis, attempt, row, 1, &admission, &policy, 1, &mut token,
                    )
                },
                0
            );
            token
        };
        let phases = |token, wanted: &[u32]| {
            for phase in wanted {
                waiting("ordered group phase did not finish", || {
                    let result = unsafe { OPERATIONS.step.unwrap()(context, token, *phase) };
                    assert!(matches!(result, 0 | 1), "phase {phase} returned {result}");
                    result == 0
                });
            }
        };
        phases(prepare(0, 1, &row), &[1, 2, 4]);
        {
            // Neither an unselected row nor a missing source may ask Product for proof.
            let shared = &host.context.asl.as_ref().unwrap().shared;
            let mut request = Admission::new(shared, admission);
            assert!(!request.authorize(local, "716701", ""));
            assert!(!request.authorize(local, "716701", "127.0.0.1"));
            assert_eq!(QUERIES.load(Ordering::Acquire), 0);
        }
        host.open_asl();
        let send = |attachment| {
            fixture
                .offers
                .send(Offer {
                    port: Uuid::from_bytes(local.station),
                    attachment,
                })
                .unwrap()
        };
        #[cfg(target_os = "linux")]
        if resource_failure {
            ALLOW.store(true, Ordering::Release);
            send(Attachment::Accept);
            waiting("real prepared peer was not published", || {
                !READY.load(Ordering::Acquire).is_null()
            });
            let raw = READY.swap(ptr::null_mut(), Ordering::AcqRel);
            let wrapper = unsafe { Box::from_raw(raw.cast::<PeerHandle>()) };
            let PeerHandle::Gateway(peer) = wrapper.as_ref() else {
                panic!("expected gateway peer");
            };
            assert!(peer.live());
            let table = host.descriptor();
            unsafe extern "C" fn step_noop(_: *mut c_void) -> i32 {
                0
            }
            let mut attached = ptr::null_mut();
            // Lower only this isolated child process soft resource limit.
            // Other station/test processes retain their original limits.
            let (resource, bound) = if unsafe { libc::geteuid() } != 0 {
                (libc::RLIMIT_NPROC, 1)
            } else {
                let status = std::fs::read_to_string("/proc/self/status").unwrap();
                let size = status
                    .lines()
                    .find_map(|line| line.strip_prefix("VmSize:"))
                    .unwrap();
                let kb: libc::rlim_t = size.split_whitespace().next().unwrap().parse().unwrap();
                (libc::RLIMIT_AS, kb * 1024)
            };
            let mut old: libc::rlimit = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::getrlimit(resource, &mut old) }, 0);
            let lowered = libc::rlimit {
                rlim_cur: bound.min(old.rlim_cur),
                rlim_max: old.rlim_max,
            };
            assert_eq!(unsafe { libc::setrlimit(resource, &lowered) }, 0);
            let result = unsafe {
                table.peer_step_attach.unwrap()(
                    context,
                    raw,
                    Some(step_noop),
                    ptr::null_mut(),
                    &mut attached,
                )
            };
            assert_eq!(unsafe { libc::setrlimit(resource, &old) }, 0);
            if !attached.is_null() {
                unsafe {
                    table.peer_step_stop.unwrap()(context, attached);
                    table.peer_step_detach.unwrap()(context, attached);
                }
            }
            assert_eq!(result, -1);
            assert!(attached.is_null());
            assert!(
                host.context
                    .asl
                    .as_ref()
                    .unwrap()
                    .shared
                    .lock()
                    .peers
                    .entries
                    .values()
                    .all(|entry| entry.phase == super::Attachment::Retiring)
            );
            drop(wrapper);
            waiting("failed callback peer remained registered", || {
                host.context
                    .asl
                    .as_ref()
                    .unwrap()
                    .shared
                    .lock()
                    .peers
                    .entries
                    .is_empty()
            });
            waiting("grouped owner did not quiesce", || host.asl_quiescent());
            assert!(host.join_asl());
            println!("ACTUAL_GATEWAY_CLOCK_THREAD_RESOURCE_PASS");
            return;
        }
        send(Attachment::Accept);
        waiting(
            "Product denial not scoped back to the selected group",
            || QUERIES.load(Ordering::Acquire) == 1,
        );
        ALLOW.store(true, Ordering::Release);
        send(Attachment::RefuseText);
        waiting(
            "worker refusal didn't cancel exactly one Product proof",
            || CANCELS.load(Ordering::Acquire) == 1,
        );
        {
            let shared = &host.context.asl.as_ref().unwrap().shared;
            let mut request = Admission::new(shared, admission);
            let other = Authority {
                account: [5; 16],
                ..local
            };
            let remote = "716701";
            let source = "127.0.0.1";
            for (id, caller, address) in [
                (other, remote, source),
                (local, "716799", source),
                (local, remote, "127.0.0.2"),
            ] {
                assert!(request.authorize(local, remote, source));
                assert!(!request.complete_peer(id, caller, address, || panic!("changed offer")));
                assert!(!request.complete_peer(local, remote, source, || panic!("reused proof")));
            }
            assert!(request.authorize(local, remote, source));
            assert!(!request.complete_peer(local, remote, source, || None));
            assert_eq!(CANCELS.load(Ordering::Acquire), 5);
        }
        assert!(READY.load(Ordering::Acquire).is_null());
        send(Attachment::Accept);
        waiting("fresh offer did not survive the late text refusal", || {
            !READY.load(Ordering::Acquire).is_null()
        });
        // The first completed wrapper is still owned by Product. A second
        // fully attached offer must release its own wrapper if Product refuses it.
        send(Attachment::Accept);
        waiting("refused completed peer was not retired", || {
            REJECTED.load(Ordering::Acquire) == 1
                && host
                    .context
                    .asl
                    .as_ref()
                    .unwrap()
                    .shared
                    .lock()
                    .peers
                    .entries
                    .len()
                    == 1
        });
        let raw = READY.swap(ptr::null_mut(), Ordering::AcqRel);
        let wrapper = unsafe { Box::from_raw(raw.cast::<PeerHandle>()) };
        let PeerHandle::Gateway(peer) = wrapper.as_ref() else {
            panic!("expected grouped lease");
        };
        assert_eq!((&*peer.codec, peer.rate), ("ulaw", 8000));
        let mut output = [b'X'; 8];
        let codec = OPERATIONS.peer_codec.unwrap();
        assert_eq!(unsafe { codec(raw, ptr::null_mut(), output.len()) }, 0);
        assert_eq!(unsafe { codec(raw, output.as_mut_ptr(), 3) }, 0);
        assert_eq!(&output, b"XXXXXXXX");
        assert_eq!(
            unsafe { OPERATIONS.peer_codec.unwrap()(raw, output.as_mut_ptr(), output.len()) },
            4
        );
        assert_eq!(&output, b"ulawXXXX");
        let read = OPERATIONS.peer_radio_ingress.unwrap();
        let handle = ptr::from_ref(wrapper.as_ref()).cast();
        type Snapshot = abi::rptadv_asl_radio_ingress_v1;
        let mut snapshot: Snapshot = unsafe { std::mem::zeroed() };
        let size = size_of::<Snapshot>() as u32;
        assert_eq!(unsafe { read(ptr::null(), &mut snapshot) }, 0);
        assert_eq!(unsafe { read(handle, ptr::null_mut()) }, -1);
        let bytes = ptr::from_mut(&mut snapshot).cast::<u8>();
        let unaligned = bytes.wrapping_add(1).cast();
        assert_eq!(unsafe { read(handle, unaligned) }, -1);
        snapshot.pcm_frames = u64::MAX;
        for (extent, version) in [(size - 1, 1), (size, 2)] {
            snapshot.struct_size = extent;
            snapshot.abi_version = version;
            assert_eq!(unsafe { read(handle, &mut snapshot) }, -1);
            assert_eq!(snapshot.pcm_frames, u64::MAX);
        }
        snapshot.struct_size = size;
        snapshot.abi_version = 1;
        assert_eq!(unsafe { read(handle, &mut snapshot) }, 1);
        assert_eq!(snapshot.key_serial, u64::MAX);
        assert_eq!(snapshot.voice_serial, u64::MAX);
        assert_eq!(snapshot.pcm_frames, 0);
        unsafe extern "C" fn step_noop(_: *mut c_void) -> i32 {
            0
        }
        let table = host.descriptor();
        let mut info: abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
        info.struct_size = size_of_val(&info) as u32;
        info.abi_version = 1;
        assert_eq!(
            unsafe { table.peer_info.unwrap()(context, raw, &mut info) },
            0
        );
        assert_eq!(unsafe { table.peer_ready.unwrap()(context, raw) }, 1);
        assert_eq!(
            unsafe { table.peer_send_digit.unwrap()(context, raw, b'X') },
            -1
        );
        let step_context = ptr::from_ref(&QUERIES).cast_mut().cast();
        let mut attached = ptr::null_mut();
        assert_eq!(
            unsafe {
                table.peer_step_attach.unwrap()(
                    context,
                    raw,
                    Some(step_noop),
                    step_context,
                    &mut attached,
                )
            },
            0
        );
        assert!(!attached.is_null());
        let mut duplicate = ptr::null_mut();
        assert_eq!(
            unsafe {
                table.peer_step_attach.unwrap()(
                    context,
                    raw,
                    Some(step_noop),
                    step_context,
                    &mut duplicate,
                )
            },
            -1
        );
        assert!(duplicate.is_null());

        row.jitter_initial_ms = 60;
        row.jitter_authored = 1;
        phases(prepare(1, 2, &row), &[1, 2, 4]);
        let traffic: Vec<_> = fixture.observed.try_iter().collect();
        let edit = traffic
            .iter()
            .find(|packet| packet["op"].get("playout").is_some())
            .unwrap();
        assert_eq!(edit["op"]["playout"]["id"], 1);
        assert_eq!(
            edit["op"]["playout"]["jitter_ms"],
            serde_json::json!([20, 60, 100])
        );
        assert_eq!(
            host.context
                .asl
                .as_ref()
                .unwrap()
                .shared
                .lock()
                .peers
                .entries
                .len(),
            1
        );

        // A committed listener may regain only the latest acknowledged configuration.
        let mut selection = traffic
            .iter()
            .map(|packet| &packet["op"]["transition"])
            .find(|step| step["phase"] == "apply" && step["ticket"] == 2)
            .unwrap()
            .clone();
        assert_eq!(selection["basis"], 1);
        selection["basis"] = 0.into();
        let next = || {
            fixture
                .observed
                .recv_timeout(Duration::from_secs(6))
                .expect("missing grouped listener receipt")
        };
        let rejoined = |old: &serde_json::Value| {
            let request = next();
            let grant = &request["grant"];
            assert_eq!(grant["station"], old["station"]);
            for field in ["worker", "listener_id", "request_id"] {
                let fresh = Uuid::parse_str(grant[field].as_str().unwrap()).unwrap();
                assert!(!fresh.is_nil());
                assert_ne!(grant[field], old[field]);
            }
            assert_eq!(request["op"]["transition"], selection);
            for phase in ["publish", "finish"] {
                let step = next();
                assert_eq!(step["grant"], *grant);
                assert_eq!(step["op"]["transition"]["phase"], phase);
                assert_eq!(step["op"]["transition"]["ticket"], 2);
            }
            grant.clone()
        };
        let queries = QUERIES.load(Ordering::Acquire);
        ALLOW.store(false, Ordering::Release);
        send(Attachment::DropListener);
        let second = rejoined(&edit["grant"]);
        waiting(
            "retired gateway lease still reports ready",
            || unsafe { table.peer_ready.unwrap()(context, raw) } == abi::RPTADV_PEER_REMOTE_HANGUP,
        );
        assert_eq!(
            unsafe { table.peer_info.unwrap()(context, raw, &mut info) },
            -1
        );
        let mut retired = ptr::null_mut();
        // A retired gateway must also terminate the ordinary read callback, without
        // delivering a stale event through the still-owned native wrapper.
        unsafe extern "C" fn count_event(context: *mut c_void, _: u32, _: *const c_void, _: usize) {
            unsafe {
                *context.cast::<usize>() += 1;
            }
        }
        let mut events = 0usize;
        assert_eq!(
            unsafe {
                table.peer_read.unwrap()(
                    context,
                    raw,
                    Some(count_event),
                    ptr::from_mut(&mut events).cast(),
                )
            },
            abi::RPTADV_PEER_REMOTE_HANGUP
        );
        assert_eq!(events, 0);
        assert_eq!(
            unsafe {
                table.peer_step_attach.unwrap()(
                    context,
                    raw,
                    Some(step_noop),
                    step_context,
                    &mut retired,
                )
            },
            -1
        );
        assert!(retired.is_null());
        unsafe {
            table.peer_step_stop.unwrap()(context, attached);
            table.peer_step_detach.unwrap()(context, attached);
        }
        drop(wrapper);
        waiting("retired grouped peer's ticket remained live", || {
            host.context
                .asl
                .as_ref()
                .unwrap()
                .shared
                .lock()
                .peers
                .entries
                .is_empty()
        });

        // A stale refusal must close the second channel. A fresh offer must ask Product.
        send(Attachment::StaleReceipt);
        assert_eq!(next()["stale_channel_closed"], true);
        let third = rejoined(&second);
        assert_eq!(QUERIES.load(Ordering::Acquire), queries);
        send(Attachment::Accept);
        let denial = next();
        assert_eq!(denial["grant"], third);
        assert_eq!(denial["state"], "deny");
        assert_eq!(QUERIES.load(Ordering::Acquire), queries + 1);
        assert!(READY.load(Ordering::Acquire).is_null());
        waiting("group was not quiescent after closing ingress", || {
            host.asl_quiescent()
        });
        assert!(host.join_asl());
        let withdrawn = next();
        assert_eq!(withdrawn["op"], "withdraw");
        assert_eq!(withdrawn["grant"], third);
        fixture.assert_no_reconnect();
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
                route: None,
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
    fn frontend_reversal_and_finalization_wait_for_owned_peers() {
        use std::time::Instant;
        unsafe extern "C" fn deny(
            _: *const abi::rptadv_asl_identity_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: *mut *mut c_void,
        ) -> i32 {
            -1
        }
        unsafe extern "C" fn complete(_: *mut c_void, _: *mut c_void) -> i32 {
            -1
        }
        unsafe extern "C" fn setter(_: *mut c_void, _: u32, _: u32, _: u32) -> i32 {
            0
        }
        fn wait(mut ready: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(Instant::now() < deadline, "peer transition timed out");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let fixture = super::super::grouped_fixture::Fixture::start();
        let mut host = HostServicesOwner::new(None).unwrap();
        fixture.install(&mut host);
        let local = Authority {
            station: [1; 16],
            account: [2; 16],
            wire: NonZeroU64::new(716702).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
            generation: NonZeroU64::MIN,
        };
        let mut row = abi::rptadv_asl_account_v2 {
            struct_size: size_of::<abi::rptadv_asl_account_v2>() as u32,
            abi_version: 2,
            id: identity(local),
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
        let policy = abi::rptadv_asl_codec_policy_v1 {
            local_node: local.wire.get(),
            remote: span(""),
            codecs: span("ulaw"),
        };
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(deny),
            complete: Some(complete),
        };
        let context = host.descriptor().context;
        let prepare = |basis, attempt, row: &abi::rptadv_asl_account_v2| {
            let mut token = ptr::null_mut();
            assert_eq!(
                unsafe {
                    OPERATIONS.prepare_with_codecs.unwrap()(
                        context, basis, attempt, row, 1, &admission, &policy, 1, &mut token,
                    )
                },
                0
            );
            assert!(!token.is_null());
            token
        };
        let step = |token, phase| {
            wait(|| {
                let result = unsafe { OPERATIONS.step.unwrap()(context, token, phase) };
                assert!(matches!(result, 0 | 1));
                result == 0
            });
        };
        let initial = prepare(0, 1, &row);
        for phase in [1, 2, 4] {
            step(initial, phase);
        }
        host.open_asl();
        let shared = host.context.asl.as_ref().unwrap().shared.clone();
        let pending = |token, phase| {
            assert_eq!(
                unsafe { OPERATIONS.step.unwrap()(context, token, phase) },
                1
            );
            wait(|| shared.lock().pending.as_ref().and_then(|p| p.reply) == Some((phase, 1)));
        };
        let (_owner, control) = crate::iax::playout::Owner::new(setter);
        let member = Member::publish(
            &shared,
            local,
            Delays::new(20, 40, 100).unwrap(),
            control,
            None,
        )
        .unwrap();
        let attach = member.attaching().unwrap();
        row.jitter_initial_ms = 60;
        row.jitter_authored = 1;
        let rollback = prepare(1, 2, &row);
        pending(rollback, 1);
        pending(rollback, 3);
        assert_eq!(
            shared.lock().published[&local.station].delays,
            Delays::new(20, 40, 100).unwrap()
        );
        attach.completed(true);
        step(rollback, 3);
        step(rollback, 4);
        assert_eq!(shared.lock().committed, NonZeroU64::new(1));

        // Retirement must retain the transaction until the unique wrapper drops.
        attach.retiring();
        let update = prepare(1, 3, &row);
        step(update, 1);
        step(update, 2);
        pending(update, 4);
        assert_eq!(shared.lock().committed, NonZeroU64::new(1));
        drop(member);
        step(update, 4);
        assert_eq!(shared.lock().committed, NonZeroU64::new(3));
        assert!(shared.lock().peers.entries.is_empty());
    }

    #[test]
    fn peer_update_waits_for_an_in_flight_attach_and_retired_wrapper_destruction() {
        unsafe extern "C" fn setter(_: *mut c_void, _: u32, _: u32, _: u32) -> i32 {
            0
        }
        let shared = Arc::new(Shared {
            state: Default::default(),
            wake: Condvar::new(),
            network: super::super::grouped_fixture::config(),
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
            id,
            shared: shared.clone(),
        };
        let prepared = Member {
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
                        route: None,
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

        // Replacement attaches are fenced until the update releases the row.
        let route = Some(("716799", "ulaw"));
        let (_owner, control) = crate::iax::playout::Owner::new(setter);
        assert!(Member::publish(&shared, authority, delays, control, route).is_none());
        shared.lock().peers.released();
        let (_owner, control) = crate::iax::playout::Owner::new(setter);
        assert!(Member::publish(&shared, authority, delays, control, route).is_none());
        let change_codec = |name: &str| {
            shared
                .lock()
                .published
                .get_mut(&authority.station)
                .unwrap()
                .codecs
                .insert("716799".into(), Arc::from([name.to_owned()]));
        };
        change_codec("ulaw");
        let (_owner, control) = crate::iax::playout::Owner::new(setter);
        let candidate = Member::publish(&shared, authority, delays, control, route).unwrap();
        change_codec("alaw");
        assert!(candidate.attaching().is_none());
        change_codec("ulaw");
        shared
            .lock()
            .peers
            .fence(&BTreeSet::from([authority.station]));
        assert!(candidate.attaching().is_none());
        shared.lock().peers.released();
        assert!(shared.lock().peers.drained(&Rows::new()));
        candidate.attaching().unwrap().retiring();
    }
}

#[cfg(test)]
mod cancelled_originate_tests {
    use super::super::{OPERATIONS, grouped_fixture, identity};
    use super::*;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };

    fn local() -> Authority {
        Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::MIN,
            wire: NonZeroU64::new(716702).unwrap(),
            port: std::num::NonZeroU16::new(4569).unwrap(),
        }
    }
    unsafe extern "C" fn deny(
        _: *const abi::rptadv_asl_identity_v1,
        _: abi::rptadv_peer_bytes_v1,
        _: abi::rptadv_peer_bytes_v1,
        _: *mut *mut c_void,
    ) -> i32 {
        -1
    }
    unsafe extern "C" fn complete(_: *mut c_void, _: *mut c_void) -> i32 {
        -1
    }
    unsafe extern "C" fn cancelled(context: *mut c_void) -> u32 {
        unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1, Ordering::AcqRel);
        0
    }

    fn select_group(host: &HostServicesOwner, local: Authority) {
        let context = host.descriptor().context;
        let id = identity(local);
        let row = abi::rptadv_asl_account_v2 {
            struct_size: size_of::<abi::rptadv_asl_account_v2>() as u32,
            abi_version: 2,
            id,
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
        let policy = abi::rptadv_asl_codec_policy_v1 {
            local_node: local.wire.get(),
            remote: span(""),
            codecs: span("ulaw"),
        };
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(deny),
            complete: Some(complete),
        };
        let mut token = ptr::null_mut();
        assert_eq!(
            unsafe {
                OPERATIONS.prepare_with_codecs.unwrap()(
                    context, 0, 1, &row, 1, &admission, &policy, 1, &mut token,
                )
            },
            0
        );
        for phase in [1, 2, 4] {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match unsafe { OPERATIONS.step.unwrap()(context, token, phase) } {
                    0 => break,
                    1 => {
                        assert!(Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    result => panic!("unexpected group phase result {result}"),
                }
            }
        }
        host.open_asl();
    }

    #[test]
    fn unselected_or_cancelled_originate_never_starts_an_outbound_worker() {
        let fixture = grouped_fixture::Fixture::start();
        let mut host = HostServicesOwner::new(None).unwrap();
        fixture.install(&mut host);
        let context = host.descriptor().context;
        let local = local();
        let id = identity(local);
        let observed = AtomicUsize::new(0);
        let callback_context = ptr::from_ref(&observed).cast_mut().cast();
        let originate = || {
            let mut out = ptr::null_mut();
            assert_eq!(
                unsafe {
                    originate_gateway(
                        context,
                        &id,
                        span("716701"),
                        span("127.0.0.1:4569"),
                        1,
                        Some(cancelled),
                        callback_context,
                        &mut out,
                    )
                },
                -1
            );
            assert!(out.is_null());
        };
        originate();
        assert_eq!(
            observed.load(Ordering::Acquire),
            0,
            "unselected account must not initiate a dial"
        );

        select_group(&host, local);
        originate();
        assert_eq!(
            observed.load(Ordering::Acquire),
            1,
            "the caller's cancellation must stop the selected route before worker creation"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while !host.asl_quiescent() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(host.join_asl());
        fixture.assert_no_reconnect();
    }

    #[test]
    fn native_asl_outbound_loses_selected_account_before_publication() {
        use crate::iax::gateway_outbound::tests::prepare_for;
        use gateway_pcm::PcmGrant;
        use rptadv_station_ipc::{Channel, service_uid};
        use serde_json::json;
        use std::os::{fd::AsFd, unix::net::UnixListener};
        type Pipe = Channel<8192>;
        unsafe extern "C" fn current(_: *mut c_void) -> u32 {
            1
        }
        let fixture = grouped_fixture::Fixture::start();
        let mut host = HostServicesOwner::new(None).unwrap();
        fixture.install(&mut host);
        let local = local();
        select_group(&host, local);
        let station = grouped_fixture::STATION;
        let sdk = grouped_fixture::sdk();
        let path =
            std::env::temp_dir().join(format!("asl-publish-loss-{}.sock", uuid::Uuid::new_v4()));
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        host.context
            .asl_outbound
            .as_mut()
            .unwrap()
            .use_test_target((path.clone(), service_uid(), std::process::id() as i32));
        let wire = rptadv_peer_support::allstarlink::Authority {
            station: local.station,
            account: local.account,
            generation: local.generation,
            wire: local.wire,
            port: local.port,
        };
        let server = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let listener = tokio::net::UnixListener::from_std(listener).unwrap();
                let (stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
                let (mut pipe, grant, worker, leg) = prepare_for(stream, service_uid(), None, station, wire).await;
                let origin_ns = sdk.now_ns();
                let mut answer = json!({"grant":grant,"endpoint":leg,"sequence":1,"state":"answered",
                    "codec":"ulaw","rate":8000,"origin_ns":origin_ns,"events":"asl-v2",
                    "text":"asl-radio-ingress-v1","lease":"supervised"});
                pipe.send(&answer).await.unwrap();
                let attachment = PcmGrant {
                    station:*station.as_bytes(),worker:*worker.as_bytes(),endpoint:*leg.as_bytes(),
                    generation:1,downlink:0,uplink:0,expires:u64::MAX,rate:8000,
                };
                let (_pump, _audio) = tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        pipe.as_ref().readable().await.unwrap();
                        match sdk.accept_offer(pipe.as_ref().as_fd(), &attachment) {
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => tokio::task::yield_now().await,
                            result => break result.unwrap(),
                        }
                    }
                }).await.unwrap();
                let mut child = tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        pipe.as_ref().readable().await.unwrap();
                        match Pipe::accept_child_stream(pipe.as_ref(), b'T') {
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => tokio::task::yield_now().await,
                            result => break result.unwrap(),
                        }
                    }
                }).await.unwrap();
                answer["state"] = json!("attached");
                pipe.send(&answer).await.unwrap();
                let control = async {
                    assert_eq!(pipe.receive().await.unwrap(), json!({"grant":grant,"op":"withdraw"}));
                    pipe.send(&json!({"grant":grant,"state":"withdrawn"})).await.unwrap();
                };
                let text = async {
                    while child.receive().await.is_ok() {
                        child.send(&json!({"grant":grant,"endpoint":leg,"sequence":1,"state":"text"})).await.unwrap();
                    }
                    std::future::pending::<()>().await;
                };
                tokio::time::timeout(Duration::from_secs(3), async {
                    tokio::select! { biased; () = control => {}, () = text => unreachable!() }
                }).await.unwrap();
            });
        });
        CLOSE_BEFORE_PUBLICATION.with(|close| assert!(!close.replace(true)));
        let mut out = ptr::null_mut();
        let id = identity(local);
        assert_eq!(
            unsafe {
                originate_gateway(
                    host.descriptor().context,
                    &id,
                    span("716799"),
                    span("127.0.0.1:54231"),
                    10,
                    Some(current),
                    ptr::null_mut(),
                    &mut out,
                )
            },
            -1
        );
        assert!(out.is_null());
        CLOSE_BEFORE_PUBLICATION
            .with(|close| assert!(!close.get(), "native originate never reached publication"));
        assert!(
            host.context
                .asl
                .as_ref()
                .unwrap()
                .shared
                .lock()
                .peers
                .entries
                .is_empty()
        );
        server.join().unwrap();
        assert!(host.join_asl());
        fixture.assert_no_reconnect();
        std::fs::remove_file(path).unwrap();
        eprintln!("ACTUAL_NATIVE_OUTBOUND_PUBLICATION_AFTER_INGRESS_CLOSE_REFUSED");
    }

    #[test]
    fn prepared_native_peer_is_not_published_without_a_selected_account() {
        assert_unpublishable_native_peer(None);
    }

    #[test]
    fn prepared_native_peer_requires_non_nil_publication_identity() {
        assert_unpublishable_native_peer(Some(uuid::Uuid::nil()));
    }

    fn assert_unpublishable_native_peer(publication_endpoint: Option<uuid::Uuid>) {
        use crate::iax::{
            gateway_outbound::{LeaseMedia, Media},
            gateway_text,
            playout::Receiver,
        };
        use gateway_pcm::PcmGrant;
        use std::os::fd::AsFd;
        let fixture = grouped_fixture::Fixture::start();
        let mut host = HostServicesOwner::new(None).unwrap();
        fixture.install(&mut host);
        let shared = &host.context.asl.as_ref().unwrap().shared;
        let sdk = grouped_fixture::sdk();
        let origin = sdk.now_ns();
        let endpoint = uuid::Uuid::new_v4();
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let grant = PcmGrant {
            station: local().station,
            worker: [3; 16],
            endpoint: *endpoint.as_bytes(),
            generation: 1,
            downlink: 0,
            uplink: 0,
            expires: origin + 2_000_000_000,
            rate: 8000,
        };
        let offer = sdk.offer(a.as_fd(), &grant).unwrap();
        let _provider = sdk.accept_offer(b.as_fd(), &grant).unwrap();
        let (mut pump, audio) = offer.confirm().unwrap();
        let (_text_owner, text) = gateway_text::Owner::pair();
        let media = Media {
            audio,
            events: pump.open_events().unwrap(),
            scheduled: pump.open_scheduled_send().unwrap(),
            text,
            codec: "ulaw".into(),
            rate: 8000,
            origin_ns: origin,
            endpoint: publication_endpoint.unwrap_or(endpoint),
        };
        let (_receiver, control) = Receiver::pair();
        let (stop, mut closed) = tokio::sync::oneshot::channel();
        assert!(
            publish_gateway(
                shared,
                local(),
                "716701".into(),
                Delays::new(20, 40, 100).unwrap(),
                sdk,
                LeaseMedia {
                    media,
                    control,
                    stop
                }
            )
            .is_none()
        );
        assert!(matches!(
            closed.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
        assert!(shared.lock().peers.entries.is_empty());
    }
}

#[cfg(test)]
thread_local! {
    static CLOSE_BEFORE_PUBLICATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

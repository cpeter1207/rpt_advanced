type Station = [u8; 16];
type Rows = BTreeMap<Station, Row>;
type Registrar = Arc<Mutex<ManagedRegistrar>>;
type PeerCodecOrders = BTreeMap<String, Arc<[String]>>;
type CodecOrders = BTreeMap<NonZeroU64, PeerCodecOrders>;

#[derive(Clone)]
struct Registration {
    version: [u8; 16],
    url: String,
    seconds: u16,
}

#[derive(Clone)]
struct Row {
    authority: Authority,
    delays: Delays,
    codecs: PeerCodecOrders,
    registration: Option<Registration>,
    worker: Option<Registrar>,
}

struct Selection {
    attempt: NonZeroU64,
    basis: Option<NonZeroU64>,
    next: Rows,
    previous: Rows,
    affected: BTreeSet<Station>,
    callbacks: abi::rptadv_asl_admission_v1,
}

struct Pending {
    selection: Arc<Selection>,
    queued: Option<u32>,
    running: bool,
    reply: Option<(u32, i32)>,
}

#[derive(Default)]
struct State {
    committed: Option<NonZeroU64>,
    last: u64,
    registrar_serial: u64,
    #[cfg(test)]
    next_registrar_start: Option<fn(&mut ManagedRegistrar) -> std::io::Result<()>>,
    #[cfg(test)]
    registrar_fixture: Option<std::path::PathBuf>,
    published: Rows,
    callbacks: Option<abi::rptadv_asl_admission_v1>,
    pending: Option<Pending>,
    peers: PeerRegistry,
    ingress: bool,
    polling: bool,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    network: NetworkAccess,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

pub(super) struct Frontend {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Frontend {
    pub(super) fn start(network: NetworkAccess) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Default::default(),
            wake: Condvar::new(),
            network,
        });
        let worker = shared.clone();
        let (started, ready) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("rpt-managed-iax".into())
            .spawn(move || match open_transport(&worker.network) {
                Ok(transport) => {
                    // The synchronous caller retains ready and immediately receives.
                    // A lost startup receiver violates that invariant: do not run.
                    started.send(Ok(())).expect("synchronous startup receiver");
                    run(worker, transport);
                }
                Err(error) => {
                    let _ = started.send(Err(error));
                }
            })?;
        ready.recv().map_err(|_| std::io::ErrorKind::BrokenPipe)??;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    pub(super) fn open_ingress(&self) {
        self.shared.lock().ingress = true;
    }

    /// The next stop attempt may enter product only after the last individual poll returned.
    pub(super) fn close_ingress(&self) -> bool {
        let mut state = self.shared.lock();
        state.ingress = false;
        !state.polling && idle_admissions(&state.peers)
    }

    pub(super) fn join(&mut self) -> bool {
        self.shared.lock().shutdown = true;
        self.shared.wake.notify_one();
        self.thread
            .take()
            .is_none_or(|thread| thread.join().is_ok())
    }
}

impl Drop for Frontend {
    fn drop(&mut self) {
        self.join();
    }
}

fn serial(next: &mut u64) -> Option<NonZeroU64> {
    *next = next.checked_add(1)?;
    NonZeroU64::new(*next)
}

fn authority(id: &abi::rptadv_asl_identity_v1) -> Option<Authority> {
    if id.reserved != 0 || id.station_uuid == [0; 16] || id.account_uuid == [0; 16] {
        return None;
    }
    Some(Authority {
        station: id.station_uuid,
        account: id.account_uuid,
        generation: NonZeroU64::new(id.generation)?,
        wire: NonZeroU64::new(id.wire)?,
        port: NonZeroU16::new(u16::try_from(id.udp_port).ok()?)?,
    })
}

fn identity(a: Authority) -> abi::rptadv_asl_identity_v1 {
    abi::rptadv_asl_identity_v1 {
        station_uuid: a.station,
        account_uuid: a.account,
        generation: a.generation.get(),
        wire: a.wire.get(),
        udp_port: a.port.get().into(),
        reserved: 0,
    }
}

unsafe fn borrowed<'a>(span: abi::rptadv_peer_bytes_v1, limit: usize) -> Option<&'a str> {
    if span.length > limit || (span.length != 0 && span.data.is_null()) {
        return None;
    }
    if span.length == 0 {
        return Some("");
    }
    std::str::from_utf8(unsafe { std::slice::from_raw_parts(span.data, span.length) }).ok()
}
unsafe fn callbacks(
    p: *const abi::rptadv_asl_admission_v1,
) -> Option<abi::rptadv_asl_admission_v1> {
    if p.is_null() || !p.is_aligned() {
        return None;
    }
    let [extent, version] = unsafe { p.cast::<[u32; 2]>().read() };
    if version != 1 || (extent as usize) < size_of::<abi::rptadv_asl_admission_v1>() {
        return None;
    }
    let table = unsafe { p.read() };
    (table.authorize.is_some() && table.complete.is_some()).then_some(table)
}

impl State {
    unsafe fn selection(
        &mut self,
        basis: u64,
        attempt: u64,
        rows: &[abi::rptadv_asl_account_v2],
        mut codec_orders: CodecOrders,
        callbacks: abi::rptadv_asl_admission_v1,
    ) -> Option<Selection> {
        let attempt = NonZeroU64::new(attempt)?;
        let basis = NonZeroU64::new(basis);
        if self.shutdown
            || self.committed != basis
            || attempt.get() <= self.last
            || self.pending.is_some()
        {
            return None;
        }
        let mut next = Rows::new();
        let mut affected = BTreeSet::new();
        let mut serial_number = self.registrar_serial;
        for input in rows {
            if input.struct_size as usize != size_of::<abi::rptadv_asl_account_v2>()
                || input.abi_version != 2
                || input.jitter_authored > 1
                || input.admission_changed > 1
            {
                return None;
            }
            let a = authority(&input.id)?;
            let codecs = codec_orders.remove(&a.wire).unwrap_or_default();
            let delays = Delays::new(
                input.jitter_min_ms,
                input.jitter_initial_ms,
                input.jitter_max_ms,
            )?;
            let url = unsafe { borrowed(input.registration_url, 4 * 1024 * 1024) }?;
            let credential = unsafe { borrowed(input.registration_credential, 4 * 1024 * 1024) }?;
            let seconds = u16::try_from(input.registration_interval_s).ok()?;
            let old = self
                .published
                .get(&a.station)
                .filter(|old| old.authority == a);
            let (registration, worker) = if credential.is_empty() {
                if input.record_version != [0; 16] {
                    return None;
                }
                (None, None)
            } else {
                if input.record_version == [0; 16] {
                    return None;
                }
                let retained = old.filter(|row| {
                    row.registration.as_ref().is_some_and(|key| {
                        (key.version, key.url.as_str(), key.seconds)
                            == (input.record_version, url, seconds)
                    })
                });
                let worker = if let Some(retained) = retained {
                    retained.worker.clone()
                } else {
                    let identity = RegistrarIdentity {
                        station: a.station,
                        account: a.account,
                        record_version: input.record_version,
                        attempt: serial(&mut serial_number)?,
                    };
                    Some(Arc::new(Mutex::new(ManagedRegistrar::prepare(
                        identity,
                        a.wire,
                        Some(url),
                        a.port,
                        seconds,
                        Some(credential),
                    )?)))
                };
                let registration = Registration {
                    version: input.record_version,
                    url: url.to_owned(),
                    seconds,
                };
                (Some(registration), worker)
            };
            if input.admission_changed != 0
                || old.is_none_or(|old| old.delays != delays || old.codecs != codecs)
            {
                affected.insert(a.station);
            }
            if next
                .insert(
                    a.station,
                    Row {
                        authority: a,
                        delays,
                        codecs,
                        registration,
                        worker,
                    },
                )
                .is_some()
            {
                return None;
            }
        }
        if !codec_orders.is_empty() {
            return None;
        }
        validate_rows(&next)?;
        affected.extend(
            self.published
                .keys()
                .filter(|id| !next.contains_key(*id))
                .copied(),
        );
        self.last = attempt.get();
        self.registrar_serial = serial_number;
        Some(Selection {
            attempt,
            basis,
            next,
            previous: self.published.clone(),
            affected,
            callbacks,
        })
    }
}

unsafe extern "C" fn prepare(
    host: *mut c_void,
    basis: u64,
    attempt: u64,
    rows: *const abi::rptadv_asl_account_v2,
    count: usize,
    product: *const abi::rptadv_asl_admission_v1,
    out: *mut *mut c_void,
) -> i32 {
    prepare_rows(
        host,
        (basis, attempt),
        (rows, count),
        product,
        || Some(CodecOrders::new()),
        out,
    )
}

fn prepare_rows(
    host: *mut c_void,
    (basis, attempt): (u64, u64),
    (rows, count): (*const abi::rptadv_asl_account_v2, usize),
    product: *const abi::rptadv_asl_admission_v1,
    codec_orders: impl FnOnce() -> Option<CodecOrders>,
    out: *mut *mut c_void,
) -> i32 {
    // The controller inventory caps the number of rows. The full slice must fit isize.
    const MAX_ROWS: usize = 32_768;
    const _: () =
        assert!(size_of::<abi::rptadv_asl_account_v2>() <= isize::MAX as usize / MAX_ROWS);

    boundary(-1, || {
        if out.is_null() || !out.is_aligned() {
            return -1;
        }
        unsafe { out.write(ptr::null_mut()) };
        let (Some(host), Some(callbacks)) = (frontend(host), unsafe { callbacks(product) }) else {
            return -1;
        };
        if count > MAX_ROWS {
            return -1;
        }
        let rows = if count == 0 {
            &[]
        } else {
            if rows.is_null() || !rows.is_aligned() {
                return -1;
            }
            unsafe { std::slice::from_raw_parts(rows, count) }
        };
        let Some(codec_orders) = codec_orders() else {
            return -1;
        };
        let mut state = host.shared.lock();
        let Some(selection) =
            (unsafe { state.selection(basis, attempt, rows, codec_orders, callbacks) })
        else {
            return -1;
        };
        let selection = Arc::new(selection);
        unsafe { out.write(Arc::as_ptr(&selection).cast_mut().cast()) };
        state.pending = Some(Pending {
            selection,
            queued: None,
            running: false,
            reply: None,
        });
        0
    })
}

unsafe extern "C" fn step(host: *mut c_void, token: *mut c_void, phase: u32) -> i32 {
    boundary(-1, || {
        let Some(host) = frontend(host) else {
            return -1;
        };
        let mut state = host.shared.lock();
        let Some(pending) = state
            .pending
            .as_mut()
            .filter(|pending| ptr::eq(Arc::as_ptr(&pending.selection).cast::<c_void>(), token))
        else {
            return -1;
        };
        if !(1..=4).contains(&phase) {
            return -1;
        }
        if pending.running || pending.queued.is_some() {
            return 1;
        }
        if let Some((completed, result)) = pending.reply.take() {
            if completed == phase && result != 1 {
                if phase == 4 && result == 0 {
                    state.pending = None;
                }
                return result;
            }
        }
        pending.queued = Some(phase);
        host.shared.wake.notify_one();
        1
    })
}

unsafe extern "C" fn observe(
    host: *mut c_void,
    id: *const abi::rptadv_asl_identity_v1,
    out: *mut u32,
) -> i32 {
    boundary(-1, || {
        if out.is_null() || !out.is_aligned() {
            return -1;
        }
        unsafe { out.write(0) };
        let (Some(host), Some(id)) = (frontend(host), unsafe { id.as_ref() }.and_then(authority))
        else {
            return -1;
        };
        let worker = {
            let state = host.shared.lock();
            let Some(row) = state
                .published
                .get(&id.station)
                .filter(|r| r.authority == id)
            else {
                return -1;
            };
            let Some(worker) = &row.worker else { return 0 };
            Arc::clone(worker)
        };
        #[cfg(test)]
        before_observing_worker();
        let observed = worker.lock().unwrap_or_else(|e| e.into_inner()).state();
        let state = host.shared.lock();
        if !state
            .published
            .get(&id.station)
            .filter(|row| row.authority == id)
            .and_then(|row| row.worker.as_ref())
            .is_some_and(|live| Arc::ptr_eq(live, &worker))
        {
            return -1;
        }
        unsafe { out.write(observed as u32) };
        0
    })
}

struct Owner {
    listeners: Listeners,
    materialized: bool,
    listeners_reversed: bool,
    applied: bool,
    published: bool,
    restored: bool,
    previous: Option<Rows>,
}

fn changed_workers<'a>(
    from: &'a Rows,
    to: &'a Rows,
) -> impl Iterator<Item = (Station, &'a Registrar)> {
    from.iter().filter_map(move |(id, row)| {
        let worker = row.worker.as_ref()?;
        (!to.get(id)
            .and_then(|old| old.worker.as_ref())
            .is_some_and(|old| Arc::ptr_eq(old, worker)))
        .then_some((*id, worker))
    })
}

fn drain(from: &Rows, to: &Rows) -> bool {
    let mut ready = true;
    for (_, worker) in changed_workers(from, to) {
        ready &= worker.lock().unwrap_or_else(|e| e.into_inner()).withdraw();
    }
    ready
}

impl Shared {
    fn start_registrars(&self, from: &Rows, to: &Rows) -> Result<(), ()> {
        for (_, worker) in changed_workers(from, to) {
            let mut worker = worker.lock().unwrap_or_else(|e| e.into_inner());
            if worker.state() == RegistrarState::Dormant {
                #[cfg(test)]
                {
                    let (override_start, fixture) = {
                        let mut state = self.lock();
                        (
                            state.next_registrar_start.take(),
                            state.registrar_fixture.clone(),
                        )
                    };
                    if let Some(start) = override_start {
                        start(&mut worker).map_err(|_| ())?;
                        continue;
                    }
                    if let Some(path) = fixture {
                        worker.start_fixture(path).map_err(|_| ())?;
                        continue;
                    }
                }
                worker.start().map_err(|_| ())?;
            }
        }
        Ok(())
    }
}

impl Owner {
    fn phase(&mut self, shared: &Shared, job: &Selection, phase: u32) -> Result<bool, ()> {
        // A completed listener reversal cannot be published or finalized while its registrars drain.
        if self.listeners_reversed && !self.restored && phase != 3 {
            return Err(());
        }
        match phase {
            1 => {
                if self.restored {
                    return Err(());
                }
                if !self.materialized {
                    prepare_transport(&mut self.listeners, job)?;
                    self.materialized = true;
                }
                shared.lock().peers.fence(&job.affected);
                if !self.applied {
                    apply_transport(&mut self.listeners, shared, job)?;
                    self.applied = true;
                }
                if !shared.lock().peers.adjust(&job.next, false)? {
                    return Ok(false);
                }
                if !drain(&job.previous, &job.next) {
                    return Ok(false);
                }
                shared.start_registrars(&job.next, &job.previous)?;
                Ok(true)
            }
            2 if self.applied && !self.restored => {
                publish_transport(&mut self.listeners, job)?;
                let mut state = shared.lock();
                state.published = job.next.clone();
                state.callbacks = Some(job.callbacks);
                self.published = true;
                Ok(true)
            }
            3 => {
                if self.restored {
                    return Ok(true);
                }
                if !drain(&job.next, &job.previous) {
                    return Ok(false);
                }
                if !shared.lock().peers.adjust(&job.previous, true)? {
                    return Ok(false);
                }
                if self.materialized && !self.listeners_reversed {
                    reverse_transport(&mut self.listeners, job)?;
                    self.listeners_reversed = true;
                }
                if self.previous.is_none() {
                    let mut restored = job.previous.clone();
                    for (id, worker) in changed_workers(&job.previous, &job.next) {
                        let mut old = worker.lock().unwrap_or_else(|e| e.into_inner());
                        if old.state() == RegistrarState::Withdrawn {
                            if !old.withdraw() {
                                return Ok(false);
                            }
                            let next = serial(&mut shared.lock().registrar_serial).ok_or(())?;
                            restored.get_mut(&id).ok_or(())?.worker =
                                Some(Arc::new(Mutex::new(old.replacement(next))));
                        }
                    }
                    self.previous = Some(restored);
                }
                let restored = self.previous.as_ref().ok_or(())?;
                shared.start_registrars(restored, &job.previous)?;
                shared.lock().published = restored.clone();
                self.restored = true;
                self.published = false;
                Ok(true)
            }
            4 => {
                if self.published {
                    if !shared.lock().peers.drained(&job.next) {
                        return Ok(false);
                    }
                    finish_transport(&mut self.listeners, job)?;
                    shared.lock().committed = Some(job.attempt);
                } else if self.materialized && !self.restored {
                    return Err(());
                }
                shared.lock().peers.released();
                self.materialized = false;
                self.listeners_reversed = false;
                self.applied = false;
                self.published = false;
                self.restored = false;
                self.previous = None;
                Ok(true)
            }
            _ => Err(()),
        }
    }
}

fn run(shared: Arc<Shared>, listeners: Listeners) {
    let mut owner = Owner {
        listeners,
        materialized: false,
        listeners_reversed: false,
        applied: false,
        published: false,
        restored: false,
        previous: None,
    };
    loop {
        let (work, callbacks) = {
            let mut state = shared.lock();
            if state.shutdown {
                return;
            }
            let work = state.pending.as_mut().and_then(|p| {
                let phase = p.queued.take()?;
                p.running = true;
                Some((p.selection.clone(), phase))
            });
            (work, state.callbacks.filter(|_| state.ingress))
        };
        if let Some((job, phase)) = work {
            let result = match owner.phase(&shared, &job, phase) {
                Ok(true) => 0,
                Ok(false) => 1,
                Err(()) => -1,
            };
            let mut state = shared.lock();
            let pending = state.pending.as_mut().expect("unacknowledged native phase");
            pending.running = false;
            pending.reply = Some((phase, result));
        }
        poll_transport(&mut owner.listeners, &shared, callbacks);
        let state = shared.lock();
        let _idle = shared.wake.wait_timeout_while(state, POLL_DELAY, |s| {
            !s.shutdown && s.pending.as_ref().is_none_or(|p| p.queued.is_none())
        });
    }
}

fn validate_rows(rows: &Rows) -> Option<()> {
    let mut wires = BTreeSet::new();
    let mut accounts = BTreeSet::new();
    rows.values()
        .all(|row| wires.insert(row.authority.wire) && accounts.insert(row.authority.account))
        .then_some(())
}

#[cfg(test)]
mod empty_lifecycle_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn empty_selection_can_repeat_rollback_before_finishing() {
        unsafe extern "C" fn no_admission(
            _: *const abi::rptadv_asl_identity_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: *mut *mut c_void,
        ) -> i32 {
            -1
        }
        unsafe extern "C" fn no_completion(_: *mut c_void, _: *mut c_void) -> i32 {
            -1
        }

        let fixture = grouped_fixture::Fixture::start();
        let mut host = HostServicesOwner::new(None).unwrap();
        fixture.install(&mut host);
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(no_admission),
            complete: Some(no_completion),
        };
        let context = host.descriptor().context;
        let mut token = ptr::null_mut();
        // No station or account is selected and no admissions are performed.
        assert_eq!(
            unsafe {
                OPERATIONS.prepare.unwrap()(context, 0, 1, ptr::null(), 0, &admission, &mut token)
            },
            0
        );
        assert!(!token.is_null());
        for phase in [1, 3, 3, 4] {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match unsafe { OPERATIONS.step.unwrap()(context, token, phase) } {
                    0 => break,
                    1 => {
                        assert!(Instant::now() < deadline, "phase {phase} timed out");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    other => panic!("phase {phase} returned {other}"),
                }
            }
        }
        let state = host.context.asl.as_ref().unwrap().shared.lock();
        assert!(state.pending.is_none());
        assert!(state.published.is_empty());
        assert!(state.committed.is_none());
    }
}

#[cfg(test)]
mod alignment_boundary_tests {
    use super::*;

    #[test]
    fn misaligned_abi_arguments_are_rejected_before_they_are_dereferenced() {
        unsafe extern "C" fn no_admission(
            _: *const abi::rptadv_asl_identity_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: *mut *mut c_void,
        ) -> i32 {
            -1
        }
        unsafe extern "C" fn no_completion(_: *mut c_void, _: *mut c_void) -> i32 {
            -1
        }

        let fixture = grouped_fixture::Fixture::start();
        let mut host = HostServicesOwner::new(None).unwrap();
        fixture.install(&mut host);
        let context = host.descriptor().context;
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(no_admission),
            complete: Some(no_completion),
        };
        // Each misaligned pointer points within its own live allocation.
        // The ABI must reject it before reading or writing anything.
        let bad_admission = ptr::from_ref(&admission)
            .cast::<u8>()
            .wrapping_add(1)
            .cast();
        let mut token = ptr::null_mut();
        assert_eq!(
            unsafe {
                OPERATIONS.prepare.unwrap()(
                    context,
                    0,
                    1,
                    ptr::null(),
                    0,
                    bad_admission,
                    &mut token,
                )
            },
            -1
        );
        assert!(token.is_null());
        let mut output = [usize::MAX; 2];
        let bad_output = output.as_mut_ptr().cast::<u8>().wrapping_add(1).cast();
        assert_eq!(
            unsafe {
                OPERATIONS.prepare.unwrap()(context, 0, 1, ptr::null(), 0, &admission, bad_output)
            },
            -1
        );
        assert_eq!(output, [usize::MAX; 2]);
        let row = std::mem::MaybeUninit::<abi::rptadv_asl_account_v2>::uninit();
        let bad_rows = row.as_ptr().cast::<u8>().wrapping_add(1).cast();
        assert_eq!(
            unsafe {
                OPERATIONS.prepare.unwrap()(context, 0, 1, bad_rows, 1, &admission, &mut token)
            },
            -1
        );
        assert!(token.is_null());
        let mut observed = [u32::MAX; 2];
        let bad_observed = observed.as_mut_ptr().cast::<u8>().wrapping_add(1).cast();
        assert_eq!(
            unsafe { OPERATIONS.observe.unwrap()(context, ptr::null(), bad_observed) },
            -1
        );
        assert_eq!(observed, [u32::MAX; 2]);

        let state = host.context.asl.as_ref().unwrap().shared.lock();
        assert!(state.pending.is_none());
        assert!(state.published.is_empty());
        assert!(state.committed.is_none());
    }
}

#[cfg(test)]
mod pending_phase_tests {
    use super::*;
    use rptadv_station_ipc::{Channel, service_uid};
    use serde_json::json;
    use std::{sync::mpsc, time::Instant};
    use uuid::Uuid;

    #[test]
    fn pending_native_apply_reports_busy_until_its_exact_receipt_arrives() {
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

        let path = std::env::temp_dir().join(format!("asl-pending-{}.sock", Uuid::new_v4()));
        let socket = std::os::unix::net::UnixListener::bind(&path).unwrap();
        socket.set_nonblocking(true).unwrap();
        let (arrived, seen) = mpsc::sync_channel(1);
        let (release, wait_release) = tokio::sync::oneshot::channel();
        let station = Uuid::new_v4();
        let worker = Uuid::new_v4();
        let listener = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(8), async {
                        let socket = tokio::net::UnixListener::from_std(socket).unwrap();
                        let (stream, _) = socket.accept().await.unwrap();
                        let mut pipe = Channel::<8192>::negotiate(stream, service_uid())
                            .await
                            .unwrap();
                        pipe.send(&json!({"worker":worker})).await.unwrap();
                        let prepare = pipe.receive().await.unwrap();
                        let grant = &prepare["grant"];
                        assert_eq!(grant["station"], json!(station));
                        assert_eq!(prepare["op"], "prepare_group");
                        pipe.send(&json!({"grant":grant,"state":"prepared"}))
                            .await
                            .unwrap();
                        assert_eq!(
                            pipe.receive().await.unwrap(),
                            json!({"grant":grant,"op":"activate"})
                        );
                        pipe.send(&json!({"grant":grant,"state":"active","registration":"off"}))
                            .await
                            .unwrap();
                        let request = pipe.receive().await.unwrap();
                        assert_eq!(request["op"]["transition"]["phase"], "apply");
                        assert_eq!(request["op"]["transition"]["ticket"], 1);
                        arrived.send(()).unwrap();
                        wait_release.await.unwrap();
                        pipe.send(&json!({"grant":grant,"state":"applied","ticket":1}))
                            .await
                            .unwrap();
                        for (phase, state) in [("publish", "published"), ("finish", "finished")] {
                            let request = pipe.receive().await.unwrap();
                            assert_eq!(request["grant"], *grant);
                            assert_eq!(request["op"]["transition"]["phase"], phase);
                            assert_eq!(request["op"]["transition"]["ticket"], 1);
                            pipe.send(&json!({"grant":grant,"state":state,"ticket":1}))
                                .await
                                .unwrap();
                        }
                        assert_eq!(
                            pipe.receive().await.unwrap(),
                            json!({"grant":grant,"op":"withdraw"})
                        );
                        pipe.send(&json!({"grant":grant,"state":"withdrawn"}))
                            .await
                            .unwrap();
                    })
                    .await
                    .unwrap();
                });
        });
        let mut host = HostServicesOwner::new(None).unwrap();
        let mut config = GroupConfig::new(station, grouped_fixture::sdk());
        config.endpoint = Some((
            path.clone(),
            service_uid(),
            std::process::id().try_into().unwrap(),
        ));
        host.install_grouped_asl(config).unwrap();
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
            registration_url: abi::rptadv_peer_bytes_v1 {
                data: ptr::null(),
                length: 0,
            },
            record_version: [0; 16],
            registration_credential: abi::rptadv_peer_bytes_v1 {
                data: ptr::null(),
                length: 0,
            },
            admission_changed: 0,
            jitter_authored: 0,
        };
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(deny),
            complete: Some(complete),
        };
        let context = host.descriptor().context;
        let mut token = ptr::null_mut();
        assert_eq!(
            unsafe { OPERATIONS.prepare.unwrap()(context, 0, 1, &row, 1, &admission, &mut token) },
            0
        );
        assert!(!token.is_null());
        assert_eq!(unsafe { OPERATIONS.step.unwrap()(context, token, 1) }, 1);
        seen.recv_timeout(Duration::from_secs(2)).unwrap();
        // The worker has received Apply but has not responded. The actual
        // frontend thread owns the in-flight phase, not a manufactured flag.
        assert_eq!(unsafe { OPERATIONS.step.unwrap()(context, token, 1) }, 1);
        {
            let state = host.context.asl.as_ref().unwrap().shared.lock();
            assert!(state.pending.as_ref().unwrap().running);
            assert!(state.published.is_empty());
        }
        release.send(()).unwrap();
        for phase in [1, 2, 4] {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match unsafe { OPERATIONS.step.unwrap()(context, token, phase) } {
                    0 => break,
                    1 => {
                        assert!(Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    result => panic!("unexpected phase result {result}"),
                }
            }
        }
        {
            let state = host.context.asl.as_ref().unwrap().shared.lock();
            assert!(state.pending.is_none());
            assert_eq!(state.committed, NonZeroU64::new(1));
        }
        assert!(host.asl_quiescent());
        assert!(host.join_asl());
        listener.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod queued_phase_lifecycle_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn queued_phase_is_not_replaced_before_the_worker_schedules_it() {
        unsafe extern "C" fn no_admission(
            _: *const abi::rptadv_asl_identity_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: abi::rptadv_peer_bytes_v1,
            _: *mut *mut c_void,
        ) -> i32 {
            -1
        }
        unsafe extern "C" fn no_completion(_: *mut c_void, _: *mut c_void) -> i32 {
            -1
        }

        let fixture = grouped_fixture::Fixture::start();
        let mut network = grouped_fixture::config();
        network.endpoint = Some(fixture.endpoint());
        let shared = Arc::new(Shared {
            state: Default::default(),
            wake: Condvar::new(),
            network,
        });
        let mut host = HostServicesOwner::new(None).unwrap();
        // The owner thread can be delayed by the scheduler after construction.
        // Defer running it until both real frontend requests have returned.
        host.context.asl = Some(Frontend {
            shared: shared.clone(),
            thread: None,
        });
        let context = host.descriptor().context;
        let admission = abi::rptadv_asl_admission_v1 {
            struct_size: size_of::<abi::rptadv_asl_admission_v1>() as u32,
            abi_version: 1,
            authorize: Some(no_admission),
            complete: Some(no_completion),
        };
        let mut token = ptr::null_mut();
        assert_eq!(
            unsafe {
                OPERATIONS.prepare.unwrap()(context, 0, 1, ptr::null(), 0, &admission, &mut token)
            },
            0
        );
        assert_eq!(unsafe { OPERATIONS.step.unwrap()(context, token, 1) }, 1);
        assert_eq!(unsafe { OPERATIONS.step.unwrap()(context, token, 2) }, 1);
        {
            let state = shared.lock();
            let pending = state.pending.as_ref().unwrap();
            assert!(!pending.running);
            assert_eq!(pending.queued, Some(1));
        }

        let worker = shared.clone();
        host.context.asl.as_mut().unwrap().thread = Some(std::thread::spawn(move || {
            let transport = open_transport(&worker.network).unwrap();
            run(worker, transport);
        }));
        for phase in [1, 3, 4] {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match unsafe { OPERATIONS.step.unwrap()(context, token, phase) } {
                    0 => break,
                    1 => {
                        assert!(Instant::now() < deadline, "phase {phase} timed out");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    other => panic!("phase {phase} returned {other}"),
                }
            }
        }
        {
            let state = shared.lock();
            assert!(state.pending.is_none());
            assert!(state.published.is_empty());
            assert!(state.committed.is_none());
        }
        assert!(host.context.asl.as_mut().unwrap().join());
    }
}

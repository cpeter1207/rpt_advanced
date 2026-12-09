//! Registry and bounded phase dispatch for the existing direct EchoLink account owners.
use super::{EchoHostContext, abi, boundary, incoming_echo};
use rptadv_peer_support::echolink::{
    abi as echo,
    host::{Accounts, Error as EchoError},
};
use rptadv_peer_support::{
    control::Client,
    echolink::{
        JitterTiming,
        host::{DirectEntry, Peer, Provider},
    },
};
use std::{
    collections::BTreeMap,
    num::NonZeroU64,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread::JoinHandle,
};
use std::{
    ffi::c_void,
    mem::size_of,
    ptr,
    sync::{Arc, Mutex},
};
#[path = "managed_echo/transition.rs"]
mod transition;
use transition::Journal;

type Station = [u8; 16];
type RowMap = BTreeMap<Station, Row>;
type Published = Arc<Mutex<RowMap>>;
type EntryPoint = unsafe extern "C" fn(*const abi::rptadv_incoming_peer_v1, *mut c_void) -> i32;

#[derive(Clone)]
struct Row {
    station: Station,
    account: [u8; 16],
    version: [u8; 16],
    label: u64,
    wire: u32,
    native: DirectEntry,
    // Fixed by activation before the native owner can enter the published rows.
    generation: u64,
}
impl Row {
    fn matches(&self, peer: &Peer) -> bool {
        // Peer construction validates both generation values as nonzero.
        peer.belongs_to(self.native.account())
            && self.generation == peer.identity().account_generation
    }
    fn observe(&self) -> Result<echo::AccountObservation, EchoError> {
        let r = self.native.account().observe()?;
        if !matches!(r.state, 1..=3)
            || r.transport != 0
            || r.node_number != self.wire
            || r.generation == 0
            || (self.generation != 0 && r.generation != self.generation)
        {
            return Err(EchoError::Contract);
        }
        Ok(r)
    }
    fn activate(&mut self) -> Result<(), EchoError> {
        unsafe { self.native.activate() }?;
        self.generation = self.observe()?.generation;
        Ok(())
    }
}
fn selected(rows: &Published, local: &str) -> Option<Row> {
    rows.lock()
        .ok()?
        .values()
        .find(|r| r.native.station() == local)
        .cloned()
}
struct Slot {
    attempt: u64,
    journal: Arc<Mutex<Journal>>,
    task: Option<(u32, JoinHandle<Result<(), EchoError>>)>,
}
struct State {
    accounts: Option<Arc<Accounts>>,
    selected: RowMap,
    basis: u64,
    last: u64,
    slot: Option<Slot>,
    shutdown: Option<JoinHandle<bool>>,
    drained: bool,
}
pub(super) struct Frontend {
    state: Mutex<State>,
    public: Published,
    closing: Arc<AtomicBool>,
    control: *const rptadv_peer_support::control::Descriptor,
    incoming: EntryPoint,
    notice: Option<fn(&str)>,
}
// The enclosing ProductRuntime retains the immutable control table to final drain.
unsafe impl Send for Frontend {}
unsafe impl Sync for Frontend {}
fn with_locked<T>(
    mutex: &Mutex<T>,
    operation: impl FnOnce(std::sync::MutexGuard<'_, T>) -> i32,
) -> i32 {
    mutex.lock().map_or(-1, operation)
}

fn retain_job<T>(job: std::io::Result<JoinHandle<T>>, retain: impl FnOnce(JoinHandle<T>)) -> i32 {
    match job {
        Ok(job) => {
            retain(job);
            1
        }
        Err(_) => -1,
    }
}

impl Frontend {
    pub(super) fn new(
        control: *const rptadv_peer_support::control::Descriptor,
        incoming: EntryPoint,
        notice: Option<fn(&str)>,
    ) -> Self {
        Self {
            state: Mutex::new(State {
                accounts: None,
                selected: RowMap::new(),
                basis: 0,
                last: 0,
                slot: None,
                shutdown: None,
                drained: false,
            }),
            public: Default::default(),
            closing: Default::default(),
            control,
            incoming,
            notice,
        }
    }
    /// Serialize frontend updates and refuse operations after a failed state owner.
    fn with_state(&self, operation: impl FnOnce(&mut State) -> i32) -> i32 {
        with_locked(&self.state, |mut state| operation(&mut state))
    }
    fn owners(&self, state: &mut State) -> Result<Arc<Accounts>, EchoError> {
        if let Some(accounts) = &state.accounts {
            return Ok(accounts.clone());
        }
        let provider = with_echo_resources(|r| unsafe {
            Provider::load(Path::new("librptadv_echolink.so.1"), r)
        })?;
        let control = Arc::new(
            unsafe { Client::open(self.control, "rpt_advanced/echolink", 512) }
                .map_err(|_| EchoError::Control)?,
        );
        let public = self.public.clone();
        let incoming = self.incoming;
        let mut accounts = Accounts::new(provider, control, move |peer| {
            if selected(&public, peer.station()).is_some_and(|row| row.matches(&peer))
                && peer.revalidate().is_ok()
            {
                unsafe { incoming_echo(incoming, peer) }
            }
        });
        if let Some(notice) = self.notice {
            accounts = accounts.with_notice(notice);
        }
        let accounts = Arc::new(accounts);
        state.accounts = Some(accounts.clone());
        Ok(accounts)
    }
    pub(super) fn current(&self, peer: &Peer) -> bool {
        !self.closing.load(Ordering::Acquire)
            && selected(&self.public, peer.station()).is_some_and(|r| r.matches(peer))
    }
    pub(super) fn dial(&self, local: &str, node: u32) -> Option<Arc<Peer>> {
        let row = selected(&self.public, local)?;
        let peer = row.native.account().dial(node).ok()?;
        self.current(&peer).then_some(peer)
    }
    pub(super) fn observe(
        &self,
        local: &str,
    ) -> Result<Option<echo::AccountObservation>, EchoError> {
        let Some(row) = selected(&self.public, local) else {
            return Ok(None);
        };
        let observation = row.observe()?;
        Ok(selected(&self.public, local)
            .filter(|live| Arc::ptr_eq(live.native.account(), row.native.account()))
            .map(|_| observation))
    }
}
/// Run a managed operation within the host boundary for a live frontend.
fn with_frontend(raw: *mut c_void, operation: impl FnOnce(&Frontend) -> i32) -> i32 {
    boundary(-1, || {
        if raw.is_null() {
            return -1;
        }
        // SAFETY: A non-null context is borrowed from the matching host table.
        let frontend = unsafe { &*ptr::addr_of!((*raw.cast::<EchoHostContext>()).managed_echo) };
        frontend.as_ref().map_or(-1, operation)
    })
}
unsafe extern "C" fn begin(raw: *mut c_void, basis: u64, attempt: u64) -> i32 {
    with_frontend(raw, |f| {
        f.with_state(|s| {
            if f.closing.load(Ordering::Acquire)
                || s.slot.is_some()
                || s.basis != basis
                || attempt <= s.last
            {
                return -1;
            }
            let journal = Journal::new(
                std::mem::take(&mut s.selected),
                f.public.clone(),
                f.closing.clone(),
                attempt,
            );
            s.slot = Some(Slot {
                attempt,
                journal: Arc::new(Mutex::new(journal)),
                task: None,
            });
            s.last = attempt;
            0
        })
    })
}
unsafe extern "C" fn row(
    raw: *mut c_void,
    attempt: u64,
    input: *const abi::rptadv_managed_echo_row_v1,
) -> i32 {
    with_frontend(raw, |f| {
        if input.is_null() || !input.is_aligned() {
            return -1;
        }
        let [size, version] = unsafe { input.cast::<[u32; 2]>().read() };
        if version != 1 || (size as usize) < size_of::<abi::rptadv_managed_echo_row_v1>() {
            return -1;
        }
        let i = unsafe { &*input };
        if i.station_uuid == [0; 16]
            || i.account_uuid == [0; 16]
            || i.credential_version == [0; 16]
            || i.local_label == 0
            || i.directory_password.length == 0
            || i.directory_password.length > 4096
            || i.directory_password.data.is_null()
            || !(1..=4).contains(&i.role)
        {
            return -1;
        }
        let p = i.settings.cast::<echo::AccountConfig>();
        if p.is_null() || !p.is_aligned() {
            return -1;
        }
        let [sz, v] = unsafe { p.cast::<[u32; 2]>().read() };
        if (sz as usize) < size_of::<echo::AccountConfig>() || v != 1 {
            return -1;
        }
        let config = unsafe { &*p };
        if config.local_node.length > 32
            || config.local_node.data.is_null()
            || unsafe {
                std::slice::from_raw_parts(config.local_node.data, config.local_node.length)
            } != i.local_label.to_string().as_bytes()
        {
            return -1;
        }
        f.with_state(|s| {
            let Some(slot) = s
                .slot
                .as_ref()
                .filter(|slot| slot.attempt == attempt && slot.task.is_none())
            else {
                return -1;
            };
            let journal = slot.journal.clone();
            let Ok(accounts) = f.owners(s) else {
                return -1;
            };
            let secret = echo::ByteSpan {
                data: i.directory_password.data,
                length: i.directory_password.length,
            };
            let timing = JitterTiming {
                minimum_ms: i.minimum_ms,
                initial_ms: i.initial_ms,
                maximum_ms: i.maximum_ms,
            };
            let Ok(native) =
                (unsafe { accounts.prepare_direct(config, secret, i.station_uuid, timing) })
            else {
                return -1;
            };
            let entry = Row {
                native,
                station: i.station_uuid,
                account: i.account_uuid,
                version: i.credential_version,
                label: i.local_label,
                wire: config.node_number,
                generation: 0,
            };
            with_locked(&journal, |mut journal| {
                if journal.insert(i.role, entry).is_err() {
                    return -1;
                }
                0
            })
        })
    })
}
unsafe extern "C" fn step(raw: *mut c_void, attempt: u64, phase: u32) -> i32 {
    with_frontend(raw, |f| step_frontend(f, attempt, phase))
}
fn step_frontend(f: &Frontend, attempt: u64, phase: u32) -> i32 {
    f.with_state(|s| {
        let accounts = s.accounts.clone();
        let Some(slot) = s.slot.as_mut().filter(|x| x.attempt == attempt) else {
            return -1;
        };
        if !(1..=4).contains(&phase) || f.closing.load(Ordering::Acquire) {
            return -1;
        }
        if let Some((_, job)) = &slot.task {
            if !job.is_finished() {
                return 1;
            }
            let (done, job) = slot.task.take().unwrap();
            let Ok(result) = job.join() else { return -1 };
            if done == phase {
                if result.is_err() {
                    return -1;
                }
                if phase == 4 {
                    let journal = slot.journal.clone();
                    return with_locked(&journal, |j| {
                        s.selected = j.selection();
                        if j.published && !j.reversed {
                            s.basis = attempt;
                        }
                        s.slot = None;
                        0
                    });
                }
                return 0;
            }
        }
        let journal = slot.journal.clone();
        let job = std::thread::Builder::new()
            .name("rpt-echo-adoption".into())
            .spawn(move || {
                if phase == 4 {
                    if let Some(accounts) = accounts {
                        accounts.drain_admissions()?;
                    }
                }
                journal.lock().map_err(|_| EchoError::Control)?.phase(phase)
            });
        retain_job(job, |job| slot.task = Some((phase, job)))
    })
}
unsafe extern "C" fn shutdown(raw: *mut c_void) -> i32 {
    with_frontend(raw, shutdown_frontend)
}
fn shutdown_frontend(f: &Frontend) -> i32 {
    f.with_state(|s| {
        f.closing.store(true, Ordering::Release);
        if s.drained {
            return 0;
        }
        if let Some(job) = &s.shutdown {
            if !job.is_finished() {
                return 1;
            }
            if s.shutdown.take().unwrap().join().unwrap_or(false) {
                s.slot = None;
                s.selected.clear();
                s.accounts = None;
                s.drained = true;
                return 0;
            }
            return -1;
        }
        if let Some(slot) = &mut s.slot {
            if slot.task.as_ref().is_some_and(|(_, j)| !j.is_finished()) {
                return 1;
            }
            if let Some((_, job)) = slot.task.take() {
                if job.join().is_err() {
                    return -1;
                }
            }
        }
        with_locked(&f.public, |mut public| {
            public.clear();
            drop(public);
            let slot = s.slot.as_ref().map(|slot| slot.journal.clone());
            let selected = s.selected.clone();
            let accounts = s.accounts.clone();
            if slot.is_none() && selected.is_empty() && accounts.is_none() {
                s.drained = true;
                return 0;
            }
            let job = std::thread::Builder::new()
                .name("rpt-echo-stop".into())
                .spawn(move || {
                    let mut ok = true;
                    if let Some(j) = slot {
                        ok &= j.lock().is_ok_and(|j| j.stop());
                    }
                    for row in selected.values() {
                        ok &= row.native.stop().is_ok();
                    }
                    if let Some(accounts) = accounts {
                        ok &= accounts.stop().is_ok();
                    }
                    ok
                });
            retain_job(job, |job| s.shutdown = Some(job))
        })
    })
}
unsafe extern "C" fn observe(
    raw: *mut c_void,
    port: *const u8,
    account: *const u8,
    label: u64,
    out: *mut abi::rptadv_managed_echo_status_v1,
) -> i32 {
    with_frontend(raw, |f| {
        let (Some(port), Some(account)) = (unsafe { port.cast::<Station>().as_ref() }, unsafe {
            account.cast::<Station>().as_ref()
        }) else {
            return -1;
        };
        let size = size_of::<abi::rptadv_managed_echo_status_v1>() as u32;
        if out.is_null()
            || !out.is_aligned()
            || unsafe { ptr::addr_of!((*out).struct_size).read() } < size
            || unsafe { ptr::addr_of!((*out).abi_version).read() } != 1
        {
            return -1;
        }
        let current = || {
            f.public
                .lock()
                .ok()?
                .get(port)
                .filter(|r| {
                    r.account == *account && r.label == label && !f.closing.load(Ordering::Acquire)
                })
                .cloned()
        };
        let Some(row) = current() else { return -1 };
        let Ok(r) = row.observe() else { return -1 };
        if !current().is_some_and(|now| Arc::ptr_eq(now.native.account(), row.native.account())) {
            return -1;
        }
        unsafe {
            out.write(abi::rptadv_managed_echo_status_v1 {
                struct_size: size,
                abi_version: 1,
                generation: r.generation,
                state: r.state,
                registered: r.registered,
                fresh: r.fresh,
                available: r.available,
            })
        };
        0
    })
}
pub(super) static OPERATIONS: abi::rptadv_managed_echo_provider_v2 =
    abi::rptadv_managed_echo_provider_v2 {
        struct_size: size_of::<abi::rptadv_managed_echo_provider_v2>() as u32,
        abi_version: 2,
        begin: Some(begin),
        row: Some(row),
        step: Some(step),
        shutdown: Some(shutdown),
        observe: Some(observe),
    };

fn with_echo_resources<T>(
    consume: impl FnOnce(&rptadv_peer_support::echolink::abi::RuntimeConfig) -> T,
) -> T {
    let jitter = Path::new(env!("RPT_ADVANCED_LIBDIR")).join("librptadv_jitter_adapter.so.1");
    let span = |value: &str| rptadv_peer_support::echolink::abi::ByteSpan {
        data: value.as_ptr(),
        length: value.len(),
    };
    let resources = rptadv_peer_support::echolink::abi::RuntimeConfig {
        gsm_library: span("librptadv_codec_gsm.so.1"),
        speex_library: span("librptadv_codec_speex.so.1"),
        jitter_library: span(
            jitter
                .to_str()
                .expect("UTF-8 build path with an ASCII filename"),
        ),
        ..Default::default()
    };
    consume(&resources)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_start_failure_does_not_publish_an_inflight_job() {
        let refused = Err::<JoinHandle<()>, _>(std::io::ErrorKind::WouldBlock.into());
        assert_eq!(retain_job(refused, |_| panic!("no job to retain")), -1);

        let mut handle = None;
        let started = std::thread::Builder::new().spawn(|| 42);
        assert_eq!(retain_job(started, |job| handle = Some(job)), 1);
        assert_eq!(handle.unwrap().join().unwrap(), 42);
    }

    fn frontend_fixture() -> Frontend {
        unsafe extern "C" fn incoming(
            _: *const abi::rptadv_incoming_peer_v1,
            _: *mut c_void,
        ) -> i32 {
            1
        }

        let control = rptadv_control_standalone_adapter::rptadv_control_standalone_descriptor_v1();
        Frontend::new(control.cast(), incoming, None)
    }

    #[test]
    fn failed_adoption_worker_blocks_phase_acknowledgement_and_stop() {
        let frontend = frontend_fixture();
        let attempt = 1;
        let journal = Arc::new(Mutex::new(Journal::new(
            RowMap::new(),
            frontend.public.clone(),
            frontend.closing.clone(),
            attempt,
        )));
        let operations: [fn(&Frontend) -> i32; 2] = [|f| step_frontend(f, 1, 4), shutdown_frontend];
        for run in operations {
            let job = std::thread::spawn(|| panic!("fixture adoption worker panicked"));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while !job.is_finished() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert_eq!(
                frontend.with_state(|state| {
                    state.slot = Some(Slot {
                        attempt,
                        journal: journal.clone(),
                        task: Some((4, job)),
                    });
                    0
                }),
                0
            );
            assert_eq!(run(&frontend), -1);
            assert_eq!(
                frontend.with_state(|state| {
                    assert_eq!(state.basis, 0);
                    assert!(!state.drained);
                    assert!(state.slot.as_ref().unwrap().task.is_none());
                    0
                }),
                0
            );
        }
    }

    #[test]
    fn poisoned_state_refuses_updates_without_running_the_operation() {
        let frontend = frontend_fixture();
        assert_eq!(
            frontend.with_state(|state| {
                state.last = 1;
                0
            }),
            0
        );

        let result = boundary(-1, || {
            frontend.with_state(|_| panic!("fixture state owner panicked"))
        });
        assert_eq!(result, -1);
        assert!(frontend.state.is_poisoned());

        let mut called = false;
        let result = boundary(-1, || {
            frontend.with_state(|_| {
                called = true;
                0
            })
        });
        assert_eq!(result, -1);
        assert!(!called);
    }
}

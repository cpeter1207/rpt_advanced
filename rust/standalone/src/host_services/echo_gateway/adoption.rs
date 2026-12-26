//! Reuse Product's v2 managed EchoLink participation and poll contract.
//! Synchronous callbacks never wait for the gateway or touch its socket.
use super::{
    Gateway, account,
    owner::{Dial, Owner, Phase, Visible, Writes},
};
use crate::host_services::{HostServicesOwner, StandaloneHostContext, abi, boundary, echo};
use std::{
    ffi::c_void,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
};

pub(super) type Entry =
    unsafe extern "C" fn(*const abi::rptadv_incoming_peer_v1, *mut c_void) -> i32;
pub(crate) struct Frontend {
    state: Mutex<State>,
    visible: Visible,
    tx: mpsc::SyncSender<Phase>,
    dial: mpsc::SyncSender<Dial>,
    closing: Arc<AtomicBool>,
}
struct State {
    owner: Option<JoinHandle<()>>,
    basis: u64,
    last: u64,
    slot: Option<Slot>,
}
struct Slot {
    writes: Writes,
    pending: Option<(u32, mpsc::Receiver<bool>)>,
    started: bool,
    published: bool,
}

impl HostServicesOwner {
    pub(crate) fn install_echo_gateway(
        &mut self,
        gateway: Gateway,
        incoming: Entry,
    ) -> Result<(), crate::runtime::RuntimeError> {
        let (tx, rx) = mpsc::sync_channel(1);
        let closing = Arc::<AtomicBool>::default();
        let close = closing.clone();
        let visible = Visible::default();
        let (dial, calls) = mpsc::sync_channel(1);
        let actor = Owner::new(gateway, visible.clone(), incoming);
        let failure = |_| crate::runtime::RuntimeError::Start;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(failure)?;
        let owner = std::thread::Builder::new()
            .name("rpt-echo-gateway".into())
            .spawn(move || runtime.block_on(actor.run(rx, calls, close)))
            .map_err(failure)?;
        self.context.echo_gateway = Some(Frontend {
            state: Mutex::new(State {
                owner: Some(owner),
                basis: 0,
                last: 0,
                slot: None,
            }),
            visible,
            tx,
            dial,
            closing,
        });
        self.descriptor.managed_echo_provider = &OPERATIONS;
        Ok(())
    }
}
impl Drop for Frontend {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        if let Some(task) = self
            .state
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .owner
            .take()
        {
            let _ = task.join();
        }
    }
}

fn with(raw: *mut c_void, apply: impl FnOnce(&Frontend, &mut State) -> i32) -> i32 {
    boundary(-1, || {
        // SAFETY: Product retains its matching host context through shutdown.
        let Some(f) = (unsafe { raw.cast::<StandaloneHostContext>().as_ref() })
            .and_then(|host| host.echo_gateway.as_ref())
        else {
            return -1;
        };
        f.state.lock().map_or(-1, |mut s| apply(f, &mut s))
    })
}
unsafe extern "C" fn begin(raw: *mut c_void, basis: u64, attempt: u64) -> i32 {
    with(raw, |f, s| {
        if f.closing.load(Ordering::Acquire)
            || s.basis != basis
            || s.last >= attempt
            || s.slot.is_some()
        {
            return -1;
        }
        s.last = attempt;
        s.slot = Some(Slot {
            writes: Vec::new(),
            started: false,
            published: false,
            pending: None,
        });
        0
    })
}
unsafe extern "C" fn row(
    raw: *mut c_void,
    attempt: u64,
    input: *const abi::rptadv_managed_echo_row_v1,
) -> i32 {
    with(raw, |f, s| {
        let Some(slot) = s.slot.as_mut().filter(|_| s.last == attempt) else {
            return -1;
        };
        if f.closing.load(Ordering::Acquire) || slot.started || slot.writes.len() >= 512 {
            return -1;
        }
        // SAFETY: the submitting Product lends its row only through this call.
        let Some(change) = (unsafe { account::capture(input) }) else {
            return -1;
        };
        slot.writes.push(change);
        0
    })
}
unsafe extern "C" fn step(raw: *mut c_void, attempt: u64, phase: u32) -> i32 {
    with(raw, |f, s| {
        let Some(slot) = s.slot.as_mut().filter(|_| s.last == attempt) else {
            return -1;
        };
        if f.closing.load(Ordering::Acquire) || !(1..=4).contains(&phase) {
            return -1;
        }
        if let Some((done, waiting)) = &slot.pending {
            let result = match waiting.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return 1,
                _ => return -1,
            };
            let done = *done;
            slot.pending = None;
            // Retain the actual worker decision even when Product advances
            // directly to finish or rollback before polling the previous ack.
            if result && matches!(done, 2 | 3) {
                slot.published = done == 2;
            }
            if done == phase {
                if !result {
                    return -1;
                }
                if phase == 4 {
                    if slot.published {
                        s.basis = attempt;
                    }
                    s.slot = None;
                }
                return 0;
            }
        }
        if phase == 1 && slot.started {
            return -1;
        }
        slot.started = true;
        let (ack, waiting) = mpsc::sync_channel(1);
        if f.tx
            .try_send(Phase {
                attempt,
                number: phase,
                writes: std::mem::take(&mut slot.writes),
                ack,
            })
            .is_err()
        {
            return -1;
        }
        slot.pending = Some((phase, waiting));
        1
    })
}
unsafe extern "C" fn shutdown(raw: *mut c_void) -> i32 {
    with(raw, |f, s| {
        f.closing.store(true, Ordering::Release);
        if s.owner.as_ref().is_some_and(|task| !task.is_finished()) {
            return 1;
        }
        if s.owner.take().is_some_and(|task| task.join().is_err()) {
            return -1;
        }
        s.slot = None;
        0
    })
}
impl Frontend {
    pub(crate) fn closing_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.closing)
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    /// Product invokes dial off the hardware executor with a live generation callback.
    pub(crate) fn dial(
        &self,
        local: &str,
        remote: u32,
        current: impl Fn() -> bool,
    ) -> Option<Box<super::qso::Peer>> {
        self.dial_until(
            local,
            remote,
            current,
            std::time::Instant::now() + std::time::Duration::from_secs(15),
        )
    }
    fn dial_until(
        &self,
        local: &str,
        remote: u32,
        current: impl Fn() -> bool,
        until: std::time::Instant,
    ) -> Option<Box<super::qso::Peer>> {
        let (key, status, worker) = self
            .visible
            .lock()
            .ok()?
            .get(&local.parse::<uuid::Uuid>().ok()?)
            .copied()?;
        if remote == 0 || status.fresh == 0 || status.registered == 0 {
            return None;
        }
        let (reply, waiting) = mpsc::sync_channel(1);
        let cancelled = Arc::<AtomicBool>::default();
        self.dial
            .try_send(Dial {
                key,
                worker,
                generation: status.generation,
                remote,
                reply,
                cancelled: cancelled.clone(),
            })
            .ok()?;
        // A local PCM grant can precede the remote answer. Keep it private
        // while the independent control owner inspects this exact attachment.
        let mut pending: Option<Box<super::qso::Peer>> = None;
        while current() && !self.closing.load(Ordering::Acquire) {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            let step = left.min(std::time::Duration::from_millis(10));
            if let Some(peer) = &pending {
                match peer.state() {
                    0 => std::thread::sleep(step),
                    1 => return pending,
                    _ => break,
                }
            } else {
                match waiting.recv_timeout(step) {
                    Ok(peer) => pending = Some(peer),
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        }
        cancelled.store(true, Ordering::Release);
        None
    }

    pub(crate) fn observation(
        &self,
        port: uuid::Uuid,
    ) -> Option<(super::Binding, echo::AccountObservation)> {
        if self.closing.load(Ordering::Acquire) {
            return None;
        }
        self.visible
            .lock()
            .ok()?
            .get(&port)
            .map(|(k, status, _)| (*k, *status))
    }
}
unsafe extern "C" fn observe(
    raw: *mut c_void,
    port: *const u8,
    account: *const u8,
    label: u64,
    out: *mut abi::rptadv_managed_echo_status_v1,
) -> i32 {
    with(raw, |f, _| {
        // SAFETY: ABI v2 supplies two readable 16-byte IDs and a sized output prefix.
        unsafe {
            let (Some(port), Some(account)) = (
                port.cast::<[u8; 16]>().as_ref(),
                account.cast::<[u8; 16]>().as_ref(),
            ) else {
                return -1;
            };
            let size = size_of::<abi::rptadv_managed_echo_status_v1>() as u32;
            if out.is_null()
                || !out.is_aligned()
                || ptr::addr_of!((*out).struct_size).read() < size
                || ptr::addr_of!((*out).abi_version).read() != 1
            {
                return -1;
            }
            let Some((key, r)) = f.observation(uuid::Uuid::from_bytes(*port)) else {
                return -1;
            };
            if key.account.as_bytes() != account || key.label != label {
                return -1;
            }
            out.write(abi::rptadv_managed_echo_status_v1 {
                struct_size: size,
                abi_version: 1,
                state: r.state,
                generation: r.generation,
                registered: r.registered,
                fresh: r.fresh,
                available: r.available,
            });
        }
        0
    })
}
static OPERATIONS: abi::rptadv_managed_echo_provider_v2 = abi::rptadv_managed_echo_provider_v2 {
    struct_size: size_of::<abi::rptadv_managed_echo_provider_v2>() as u32,
    abi_version: 2,
    begin: Some(begin),
    row: Some(row),
    step: Some(step),
    shutdown: Some(shutdown),
    observe: Some(observe),
};

#[cfg(test)]
#[path = "adoption_fault_tests.rs"]
mod tests;

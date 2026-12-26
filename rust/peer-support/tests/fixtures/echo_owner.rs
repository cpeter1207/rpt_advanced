//! Isolated ABI fixture: reject early context destruction while an account survives.
#[path = "../../src/echolink/abi.rs"]
pub mod abi;
use std::{
    ffi::c_void,
    mem::size_of,
    ptr,
    sync::atomic::{AtomicU8, AtomicUsize, Ordering},
};

static CONTEXTS: AtomicUsize = AtomicUsize::new(0);
static ACCOUNTS: AtomicUsize = AtomicUsize::new(0);
static PEERS: AtomicUsize = AtomicUsize::new(0);
static PENDING_VALIDATIONS: AtomicUsize = AtomicUsize::new(0);
/// Observe real queued incoming claims without constructing host-private state.
#[unsafe(no_mangle)]
pub extern "C" fn fixture_pending_validations() -> usize {
    PENDING_VALIDATIONS.load(Ordering::Acquire)
}
static UPDATES: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
static ACCOUNT_CALLBACKS: std::sync::Mutex<Vec<(usize, abi::EventFn, usize)>> =
    std::sync::Mutex::new(Vec::new());
static ACCOUNT_STATE: AtomicUsize = AtomicUsize::new(2);
static STOP_REJECTIONS: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
pub extern "C" fn fixture_stop_rejections() -> usize {
    STOP_REJECTIONS.load(Ordering::Acquire)
}
static DISABLED_STOP_FAILURE: AtomicUsize = AtomicUsize::new(0);
static RECORD_FAULT: AtomicUsize = AtomicUsize::new(0);
/// Mutate one copied foreign record while retaining every real fixture owner.
#[unsafe(no_mangle)]
pub extern "C" fn fixture_record_fault(selected: usize) {
    RECORD_FAULT.store(selected, Ordering::Release);
}
static ACCOUNT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(4);
thread_local! { static NOTIFYING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

type ObserveHook = (unsafe extern "C" fn(*mut c_void), *mut c_void);
thread_local! {
    static OBSERVE_ONCE: std::cell::Cell<Option<ObserveHook>> = const { std::cell::Cell::new(None) };
}

/// Pause one copied status response on this thread before it returns to the host.
///
/// # Safety
/// The context must remain valid for the callback through this thread's next observation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fixture_on_account_observe(
    callback: unsafe extern "C" fn(*mut c_void),
    context: *mut c_void,
) {
    OBSERVE_ONCE.set(Some((callback, context)));
}

#[unsafe(no_mangle)]
pub extern "C" fn fixture_account_event(
    state: u32,
    snapshot_generation: u64,
    event_generation: u64,
) {
    ACCOUNT_STATE.store(state as usize, Ordering::Release);
    ACCOUNT_GENERATION.store(snapshot_generation, Ordering::Release);
    let callbacks = ACCOUNT_CALLBACKS.lock().unwrap().clone();
    NOTIFYING.set(true);
    for (_, callback, context) in callbacks {
        unsafe {
            callback(
                context as *mut c_void,
                &abi::Event {
                    struct_size: size_of::<abi::Event>() as u32,
                    kind: 0,
                    qso: ptr::null_mut(),
                    generation: event_generation,
                    status: if matches!(state, 3 | 7) {
                        abi::Status::Failed
                    } else {
                        abi::Status::Ok
                    },
                    taken: ptr::null_mut(),
                },
            )
        };
    }
    NOTIFYING.set(false);
}

/// Malformed/unknown notifications retain no borrowed payload or QSO owner.
#[unsafe(no_mangle)]
pub extern "C" fn fixture_account_event_kind(kind: u32) {
    let callbacks = ACCOUNT_CALLBACKS.lock().unwrap().clone();
    for (_, callback, context) in callbacks {
        let event = abi::Event {
            struct_size: size_of::<abi::Event>() as u32,
            kind,
            qso: ptr::null_mut(),
            generation: 4,
            status: abi::Status::Ok,
            taken: ptr::null_mut(),
        };
        unsafe {
            callback(
                context as *mut c_void,
                if kind == u32::MAX {
                    ptr::null()
                } else {
                    &event
                },
            )
        };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn fixture_update_count() -> usize {
    UPDATES.lock().unwrap().len()
}
/// Reversible foreign teardown failure; a retry can later establish quiescence.
#[unsafe(no_mangle)]
pub extern "C" fn fixture_disabled_stop_failure(enabled: u32) {
    // Fail the activated owner only, not an inactive prepared snapshot that
    // happens to carry the same disabled node value after snapshot exchange.
    let owner = if enabled == 0 {
        0
    } else {
        ACCOUNT_CALLBACKS
            .lock()
            .unwrap()
            .iter()
            .find(|(owner, _, _)| unsafe { *(*owner as *const u32) } == 0)
            .expect("an activated disabled fixture owner")
            .0
    };
    DISABLED_STOP_FAILURE.store(owner, Ordering::Release);
}
#[unsafe(no_mangle)]
pub extern "C" fn fixture_update(index: usize) -> u64 {
    UPDATES
        .lock()
        .unwrap()
        .get(index)
        .copied()
        .unwrap_or(u64::MAX)
}

const CLOSED_QSO: u8 = 0;
const CURRENT_INCOMING_QSO: u8 = 1;
const OUTBOUND_QSO: u8 = 2;
const CLOSE_AFTER_CLAIM: u8 = 3;
const ADVANCED_ACCOUNT_GENERATION: u8 = 4;

fn allocate_peer(state: u8) -> *mut abi::Qso {
    PEERS.fetch_add(1, Ordering::SeqCst);
    Box::into_raw(Box::new(AtomicU8::new(state))).cast()
}

#[unsafe(no_mangle)]
pub extern "C" fn fixture_peer() -> *mut abi::Qso {
    allocate_peer(CURRENT_INCOMING_QSO)
}
#[unsafe(no_mangle)]
pub extern "C" fn fixture_outbound_peer() -> *mut abi::Qso {
    allocate_peer(OUTBOUND_QSO)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fixture_peer_destroy(peer: *mut abi::Qso) {
    assert_ne!(PEERS.fetch_sub(1, Ordering::SeqCst), 0);
    unsafe { drop(Box::from_raw(peer.cast::<AtomicU8>())) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fixture_expire(peer: *mut abi::Qso) {
    let state = unsafe { &*peer.cast::<AtomicU8>() };
    state.store(CLOSED_QSO, Ordering::Release);
}
unsafe extern "C" fn validate(peer: *const abi::Qso, output: *mut abi::PeerInfo) -> abi::Status {
    PENDING_VALIDATIONS.fetch_add(1, Ordering::AcqRel);
    let state = unsafe { &*peer.cast::<AtomicU8>() };
    match state.load(Ordering::Acquire) {
        CLOSED_QSO => abi::Status::Closed,
        CLOSE_AFTER_CLAIM => {
            let status = unsafe { info(peer, output) };
            state.store(CLOSED_QSO, Ordering::Release);
            status
        }
        _ => unsafe { info(peer, output) },
    }
}
unsafe extern "C" fn info(peer: *const abi::Qso, output: *mut abi::PeerInfo) -> abi::Status {
    let bytes = |value: &'static [u8]| abi::ByteSpan {
        data: value.as_ptr(),
        length: value.len(),
    };
    let state = unsafe { &*peer.cast::<AtomicU8>() }.load(Ordering::Acquire);
    unsafe {
        output.write(abi::PeerInfo {
            struct_size: size_of::<abi::PeerInfo>() as u32,
            abi_version: 1,
            node_number: u32::MAX,
            capabilities: 14,
            account_generation: if state == ADVANCED_ACCOUNT_GENERATION {
                5
            } else {
                4
            },
            qso_generation: 9,
            callsign: bytes(b"W1XYZ-R"),
            local_node: bytes(b"524950"),
            source: if state == OUTBOUND_QSO {
                bytes(b"")
            } else {
                bytes(b"127.0.0.2:49152")
            },
        })
    };
    let out = unsafe { &mut *output };
    match RECORD_FAULT.load(Ordering::Acquire) {
        1 => out.struct_size = 0,
        2 => out.abi_version = 0,
        3 => out.node_number = 0,
        4 => out.account_generation = 0,
        5 => out.qso_generation = 0,
        6 => out.capabilities = 16,
        7 => out.capabilities = 2,
        8 => out.callsign.length = 16,
        9 => out.callsign.data = ptr::null(),
        10 => out.callsign = bytes(&[0xff]),
        11 => out.callsign.length = 0,
        12 => out.local_node.length = 0,
        13 => out.local_node = bytes(b"bad"),
        14 => out.source.length = 65,
        15 => {
            out.source = abi::ByteSpan {
                data: ptr::null(),
                length: 1,
            }
        }
        16 => out.source = bytes(b"not-an-endpoint"),
        17 => out.local_node.length = 33,
        18 => out.local_node = bytes(&[0xff]),
        19 => out.qso_generation = 10,
        21 => out.capabilities = 6,
        22 => out.callsign = bytes(b"bad\x07call"),
        23 => out.local_node = bytes(b"508422"),
        _ => (),
    }
    abi::Status::Ok
}
fn offer_pending(callback: abi::EventFn, context: *mut c_void, state: u8) -> u32 {
    let peer = allocate_peer(state);
    let mut taken = 0;
    let event = abi::Event {
        struct_size: size_of::<abi::Event>() as u32,
        kind: 1,
        qso: peer,
        generation: 9,
        status: abi::Status::Pending,
        taken: &mut taken,
    };
    unsafe { callback(context, &event) };
    if taken != 1 {
        unsafe { fixture_peer_destroy(peer) };
    }
    taken
}

/// Offer a real fixture QSO through the single registered account callback.
///
/// # Safety
/// The test retains that account and callback context for the entire call.
#[cfg(managed)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fixture_offer_published_peer(scenario: u32) -> u32 {
    let state = match scenario {
        0 => CURRENT_INCOMING_QSO,
        1 => ADVANCED_ACCOUNT_GENERATION,
        2 => CLOSE_AFTER_CLAIM,
        _ => return 0,
    };
    let (callback, context) = {
        let callbacks = ACCOUNT_CALLBACKS.lock().unwrap();
        let [(_, callback, context)] = callbacks.as_slice() else {
            return 0;
        };
        (*callback, *context)
    };
    offer_pending(callback, context as *mut c_void, state)
}

unsafe extern "C" fn activate(
    account: *mut abi::Account,
    callback: Option<abi::EventFn>,
    context: *mut c_void,
) -> abi::Status {
    if unsafe { *account.cast::<u32>() } == 42 {
        return abi::Status::Full;
    }
    if let Some(callback) = callback {
        ACCOUNT_CALLBACKS
            .lock()
            .unwrap()
            .retain(|(owner, _, _)| *owner != account as usize);
        ACCOUNT_CALLBACKS
            .lock()
            .unwrap()
            .push((account as usize, callback, context as usize));
        unsafe {
            callback(
                context,
                &abi::Event {
                    struct_size: size_of::<abi::Event>() as u32,
                    kind: 0,
                    qso: ptr::null_mut(),
                    generation: 4,
                    status: abi::Status::Ok,
                    taken: ptr::null_mut(),
                },
            )
        };
        if unsafe { *account.cast::<u32>() } == 7 {
            offer_pending(callback, context, CURRENT_INCOMING_QSO);
        }
    }
    abi::Status::Ok
}
unsafe extern "C" fn reconfigure(
    _: *mut abi::Account,
    config: *const abi::AccountConfig,
    _: *const abi::AccountSecrets,
) -> abi::Status {
    if unsafe { (*config).node_number } == 42 {
        abi::Status::Full
    } else {
        abi::Status::Ok
    }
}
unsafe extern "C" fn apply(target: *mut abi::Account, prepared: *mut abi::Account) -> abi::Status {
    UPDATES.lock().unwrap().push(
        (u64::from(unsafe { *target.cast::<u32>() }) << 32)
            | u64::from(unsafe { *prepared.cast::<u32>() }),
    );
    if unsafe { *prepared.cast::<u32>() } == 42 {
        return abi::Status::Full;
    }
    unsafe { ptr::swap(target.cast::<u32>(), prepared.cast::<u32>()) };
    abi::Status::Ok
}
unsafe extern "C" fn account_observe(
    account: *const abi::Account,
    out: *mut abi::AccountObservation,
) -> abi::Status {
    assert!(
        !NOTIFYING.get(),
        "account observation reentered its notification callback"
    );
    unsafe {
        out.write(abi::AccountObservation {
            struct_size: size_of::<abi::AccountObservation>() as u32,
            abi_version: 1,
            node_number: if cfg!(managed) {
                *account.cast::<u32>()
            } else {
                0
            },
            state: ACCOUNT_STATE.load(Ordering::Acquire) as u32,
            generation: ACCOUNT_GENERATION.load(Ordering::Acquire),
            directory_failures: 7,
            ..Default::default()
        })
    };
    let out = unsafe { &mut *out };
    match RECORD_FAULT.load(Ordering::Acquire) {
        32 => out.struct_size = 0,
        33 => out.abi_version = 0,
        34 => out.state = 8,
        35 => out.transport = 2,
        36 => out.fresh = 2,
        37 => out.registered = 2,
        38 => out.available = 2,
        39 => return abi::Status::Failed,
        40 => out.transport = 1,
        41 => out.node_number = 9000,
        _ => (),
    }
    if let Some((callback, context)) = OBSERVE_ONCE.take() {
        unsafe { callback(context) };
    }
    abi::Status::Ok
}
unsafe extern "C" fn peer_observe(
    _: *const abi::Qso,
    out: *mut abi::PeerObservation,
) -> abi::Status {
    unsafe {
        out.write(abi::PeerObservation {
            struct_size: size_of::<abi::PeerObservation>() as u32,
            abi_version: 1,
            state: 2,
            first_cause: 4,
            codec_plc_samples: 640,
            ingress_full_packets: 12,
            ingress_queued_packets: 3,
            ingress_capacity_packets: 64,
            ingress_retained_bytes: 123,
            ..Default::default()
        })
    };
    let out = unsafe { &mut *out };
    match RECORD_FAULT.load(Ordering::Acquire) {
        48 => out.struct_size = 0,
        49 => out.abi_version = 0,
        50 => out.state = 4,
        51 => out.first_cause = 7,
        52 => out.codec = 2,
        53 => out.transport = 2,
        54 => out.raw_receiving = 2,
        55 => out.selected = 2,
        56 => return abi::Status::Failed,
        _ => (),
    }
    abi::Status::Ok
}
unsafe extern "C" fn dial(
    _: *mut abi::Account,
    node: u32,
    output: *mut *mut abi::Qso,
) -> abi::Status {
    unsafe { output.write(ptr::null_mut()) };
    if node != u32::MAX && node != 42 {
        return abi::Status::Failed;
    }
    unsafe { output.write(fixture_outbound_peer()) };
    abi::Status::Ok
}
struct Registration {
    step: abi::StepFn,
    context: *mut c_void,
    stopped: std::sync::atomic::AtomicBool,
}
unsafe extern "C" fn attach(
    _: *mut abi::Context,
    _: *mut abi::Qso,
    step: Option<abi::StepFn>,
    context: *mut c_void,
    out: *mut *mut abi::Registration,
) -> abi::Status {
    if RECORD_FAULT.load(Ordering::Acquire) == 65 {
        unsafe { out.write(ptr::null_mut()) };
        return abi::Status::Failed;
    }
    let step = step.unwrap();
    unsafe { step(context) };
    unsafe {
        out.write(
            Box::into_raw(Box::new(Registration {
                step,
                context,
                stopped: std::sync::atomic::AtomicBool::new(false),
            }))
            .cast(),
        )
    };
    abi::Status::Ok
}
unsafe extern "C" fn deadline(_: *mut abi::Qso, after: u64) -> abi::Status {
    assert!(after == 123456 || after == u64::MAX);
    abi::Status::Ok
}
unsafe extern "C" fn read(
    _: *mut abi::Qso,
    completion: u32,
    sink: *const abi::PcmSink,
    text: Option<abi::TextFn>,
    context: *mut c_void,
    out: *mut abi::ReadResult,
) -> abi::Status {
    if completion == 3 {
        return abi::Status::Failed;
    }
    let mut result = abi::ReadResult::default();
    if let Some(sink) = unsafe { sink.as_ref() } {
        assert!(completion <= 2);
        result.state = 1;
        if completion == 0 {
            assert_eq!(
                unsafe {
                    sink.audio.unwrap()(sink.context, 800, [0.25, 0.5, -0.25].as_ptr(), 3, 1)
                },
                2
            );
            assert_eq!(unsafe { sink.gap.unwrap()(sink.context, 803, 160) }, 80);
            result.progress = 2;
            result.activity = 1;
            result.finish_pending = 1;
        } else {
            result.progress = 3;
            result.activity = 2;
        }
    }
    if let Some(text) = text {
        result.represented_node_number = 123456;
        unsafe { text(context, span(b"W1ABC"), span(b"hello")) };
    }
    unsafe { out.write(result) };
    abi::Status::Ok
}
#[repr(C)]
struct EncodeResult {
    size: u32,
    status: u32,
    consumed: usize,
    bytes: usize,
    start: u64,
    source: u32,
    packet: u32,
    required: usize,
}
unsafe extern "C" fn encode(
    _: *mut abi::Qso,
    pcm: *const f32,
    count: usize,
    _: *mut u8,
    capacity: usize,
    flush: u32,
    result: *mut c_void,
) -> abi::Status {
    if flush == 8 {
        return abi::Status::Failed;
    }
    if count == 0 {
        assert_eq!((capacity, flush), (0, 7));
    } else {
        assert_eq!(
            unsafe { std::slice::from_raw_parts(pcm, count) },
            [0.25, -0.25]
        );
        assert_eq!((capacity, flush), (4, 7));
    }
    let result = unsafe { &mut *result.cast::<EncodeResult>() };
    assert_eq!(result.size, size_of::<EncodeResult>() as u32);
    result.status = 2;
    result.consumed = 0;
    result.bytes = 0;
    result.required = 12;
    abi::Status::Ok
}
unsafe extern "C" fn reset(_: *mut abi::Qso) -> abi::Status {
    if RECORD_FAULT.load(Ordering::Acquire) == 57 {
        return abi::Status::Failed;
    }
    abi::Status::Ok
}
unsafe extern "C" fn send(
    _: *mut abi::Qso,
    bytes: abi::ByteSpan,
    frames: u32,
    timestamp: u32,
) -> abi::Status {
    assert_eq!((frames, timestamp), (160, 4567));
    match unsafe { std::slice::from_raw_parts(bytes.data, bytes.length) } {
        b"ok" => abi::Status::Ok,
        b"full" => abi::Status::Full,
        b"pending" => abi::Status::Pending,
        _ => abi::Status::Failed,
    }
}
unsafe extern "C" fn elapsed(_: *const abi::Qso, out: *mut u64) -> abi::Status {
    if RECORD_FAULT.load(Ordering::Acquire) == 57 {
        return abi::Status::Failed;
    }
    unsafe { out.write(0x1_0000_0007) };
    abi::Status::Ok
}
fn span(bytes: &[u8]) -> abi::ByteSpan {
    abi::ByteSpan {
        data: bytes.as_ptr(),
        length: bytes.len(),
    }
}
unsafe extern "C" fn text(
    _: *mut abi::Qso,
    sender: abi::ByteSpan,
    body: abi::ByteSpan,
) -> abi::Status {
    assert_eq!(
        unsafe { std::slice::from_raw_parts(sender.data, sender.length) },
        b"W1ABC"
    );
    assert_eq!(
        unsafe { std::slice::from_raw_parts(body.data, body.length) },
        b"hello"
    );
    abi::Status::Ok
}
unsafe extern "C" fn registration_stop(registration: *mut abi::Registration) {
    unsafe { &*registration.cast::<Registration>() }
        .stopped
        .store(true, Ordering::Release);
}
unsafe extern "C" fn registration_wake(registration: *mut abi::Registration) {
    let registration = unsafe { &*registration.cast::<Registration>() };
    if !registration.stopped.load(Ordering::Acquire) {
        unsafe { (registration.step)(registration.context) };
    }
}
unsafe extern "C" fn registration_detach(registration: *mut abi::Registration) {
    unsafe { drop(Box::from_raw(registration.cast::<Registration>())) };
}

unsafe extern "C" fn create(
    _: *const abi::RuntimeConfig,
    out: *mut *mut abi::Context,
) -> abi::Status {
    if RECORD_FAULT.load(Ordering::Acquire) == 82 {
        unsafe { out.write(ptr::null_mut()) };
        return abi::Status::Failed;
    }
    assert_eq!(CONTEXTS.fetch_add(1, Ordering::SeqCst), 0);
    assert_eq!(ACCOUNTS.load(Ordering::SeqCst), 0);
    unsafe { out.write(Box::into_raw(Box::new(1_u8)).cast()) };
    abi::Status::Ok
}
unsafe extern "C" fn destroy_context(context: *mut abi::Context) {
    assert_eq!(ACCOUNTS.load(Ordering::SeqCst), 0);
    CONTEXTS.fetch_sub(1, Ordering::SeqCst);
    unsafe { drop(Box::from_raw(context.cast::<u8>())) };
}
static ACCOUNT_TIMING_CAPTURE: AtomicUsize = AtomicUsize::new(usize::MAX);

#[unsafe(no_mangle)]
pub extern "C" fn fixture_account_timing_begin() {
    ACCOUNT_TIMING_CAPTURE.store(0, Ordering::Release);
}

#[unsafe(no_mangle)]
pub extern "C" fn fixture_account_timing() -> usize {
    ACCOUNT_TIMING_CAPTURE.load(Ordering::Acquire)
}

unsafe extern "C" fn prepare(
    _: *mut abi::Context,
    config: *const abi::AccountConfig,
    _: *const abi::AccountSecrets,
    out: *mut *mut abi::Account,
) -> abi::Status {
    if RECORD_FAULT.load(Ordering::Acquire) == 64 {
        unsafe { out.write(ptr::null_mut()) };
        return abi::Status::Failed;
    }
    if ACCOUNT_TIMING_CAPTURE.load(Ordering::Acquire) != usize::MAX {
        ACCOUNT_TIMING_CAPTURE.store(0, Ordering::Release);
    }
    unsafe { prepare_account(config, out) }
}

unsafe fn prepare_account(
    config: *const abi::AccountConfig,
    out: *mut *mut abi::Account,
) -> abi::Status {
    ACCOUNTS.fetch_add(1, Ordering::SeqCst);
    unsafe { out.write(Box::into_raw(Box::new((*config).node_number)).cast()) };
    abi::Status::Ok
}
unsafe extern "C" fn stop(account: *mut abi::Account) -> abi::Status {
    if (cfg!(managed) && RECORD_FAULT.load(Ordering::Acquire) == 80)
        || account as usize == DISABLED_STOP_FAILURE.load(Ordering::Acquire)
    {
        STOP_REJECTIONS.fetch_add(1, Ordering::Release);
        return abi::Status::Failed;
    }
    if CONTEXTS.load(Ordering::SeqCst) == 1 && unsafe { *account.cast::<u32>() } != 99 {
        abi::Status::Ok
    } else {
        abi::Status::Failed
    }
}
unsafe extern "C" fn destroy(account: *mut abi::Account) {
    ACCOUNT_CALLBACKS
        .lock()
        .unwrap()
        .retain(|(owner, _, _)| *owner != account as usize);
    ACCOUNTS.fetch_sub(1, Ordering::SeqCst);
    unsafe { drop(Box::from_raw(account.cast::<u32>())) };
}

#[unsafe(no_mangle)]
pub extern "C" fn fixture_contexts() -> usize {
    CONTEXTS.load(Ordering::SeqCst)
}

#[unsafe(no_mangle)]
pub extern "C" fn fixture_accounts() -> usize {
    ACCOUNTS.load(Ordering::SeqCst)
}
#[unsafe(no_mangle)]
pub extern "C" fn fixture_peers() -> usize {
    PEERS.load(Ordering::SeqCst)
}

#[cfg(managed)]
#[repr(C)]
struct Timing {
    minimum: u32,
    initial: u32,
    maximum: u32,
}
#[cfg(managed)]
#[repr(C)]
#[derive(Clone, Copy)]
struct Receipt {
    size: u32,
    version: u32,
    attempt: u64,
    generation: u64,
    outcome: u32,
    reserved: u32,
}
#[cfg(managed)]
static EXCHANGE_REPLY: std::sync::Mutex<Option<(abi::Status, Receipt)>> =
    std::sync::Mutex::new(None);
#[cfg(managed)]
static PENDING_EXCHANGES: AtomicUsize = AtomicUsize::new(0);

#[cfg(managed)]
#[unsafe(no_mangle)]
pub extern "C" fn fixture_pending_exchanges() -> usize {
    PENDING_EXCHANGES.load(Ordering::Acquire)
}
#[cfg(managed)]
/// Return one controlled receipt without mutating either native owner.
/// The caller supplies a complete readable Receipt for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fixture_exchange_reply(status: abi::Status, receipt: *const c_void) {
    let receipt = unsafe { receipt.cast::<Receipt>().read() };
    *EXCHANGE_REPLY.lock().unwrap() = Some((status, receipt));
}
#[cfg(managed)]
unsafe extern "C" fn stage(_: *mut abi::Account, timing: *const Timing) -> abi::Status {
    let value = unsafe { &*timing };
    if value.minimum <= value.initial && value.initial <= value.maximum {
        abi::Status::Ok
    } else {
        abi::Status::Invalid
    }
}
#[cfg(managed)]
unsafe extern "C" fn swap(
    target: *mut abi::Account,
    candidate: *mut abi::Account,
    attempt: u64,
    output: *mut Receipt,
) -> abi::Status {
    if let Some((status, receipt)) = EXCHANGE_REPLY.lock().unwrap().take() {
        unsafe { output.write(receipt) };
        return status;
    }
    if RECORD_FAULT.load(Ordering::Acquire) == 81 {
        PENDING_EXCHANGES.fetch_add(1, Ordering::Release);
        return abi::Status::Full;
    }
    let status = unsafe { apply(target, candidate) };
    let receipt = unsafe { &mut *output };
    receipt.attempt = attempt;
    receipt.generation = ACCOUNT_GENERATION.load(Ordering::Acquire);
    if status == abi::Status::Ok {
        receipt.outcome = 2;
        status
    } else {
        receipt.outcome = 3;
        abi::Status::Failed
    }
}
#[cfg(managed)]
#[repr(C)]
struct Managed {
    base: abi::Descriptor,
    egress: [usize; 2],
    stage: unsafe extern "C" fn(*mut abi::Account, *const Timing) -> abi::Status,
    swap: unsafe extern "C" fn(
        *mut abi::Account,
        *mut abi::Account,
        u64,
        *mut Receipt,
    ) -> abi::Status,
}
#[unsafe(no_mangle)]
pub extern "C" fn rptadv_echolink_descriptor_v1() -> *const abi::Descriptor {
    static TABLE: abi::Descriptor = abi::Descriptor {
        struct_size: size_of::<abi::Descriptor>() as u32,
        abi_version: 1,
        capability: *b"rptadv.echolink.v1\0\0\0\0\0\0",
        capabilities: if cfg!(network) {
            15
        } else if cfg!(partial) {
            3
        } else {
            1
        },
        context_create: Some(create),
        context_destroy: Some(destroy_context),
        account_prepare: Some(prepare),
        account_stop: Some(stop),
        account_destroy: Some(destroy),
        account_activate: if cfg!(network) { Some(activate) } else { None },
        account_reconfigure: if cfg!(network) {
            Some(reconfigure)
        } else {
            None
        },
        dial: if cfg!(network) { Some(dial) } else { None },
        validate_pending: if cfg!(network) { Some(validate) } else { None },
        peer_info: if cfg!(network) { Some(info) } else { None },
        peer_attach: if cfg!(network) { Some(attach) } else { None },
        peer_stop: if cfg!(network) {
            Some(registration_stop)
        } else {
            None
        },
        peer_detach: if cfg!(network) {
            Some(registration_detach)
        } else {
            None
        },
        peer_wake: if cfg!(network) {
            Some(registration_wake)
        } else {
            None
        },
        peer_set_deadline: if cfg!(network) { Some(deadline) } else { None },
        peer_destroy: if cfg!(network) {
            Some(fixture_peer_destroy)
        } else {
            None
        },
        peer_read: if cfg!(network) { Some(read) } else { None },
        peer_prepare_audio: if cfg!(network) { Some(encode) } else { None },
        peer_reset_encoder: if cfg!(network) { Some(reset) } else { None },
        peer_send_prepared: if cfg!(network) { Some(send) } else { None },
        peer_elapsed_ms: if cfg!(network) { Some(elapsed) } else { None },
        peer_send_text: if cfg!(network) { Some(text) } else { None },
        account_apply_prepared: if cfg!(network) { Some(apply) } else { None },
        account_observe: if cfg!(network) {
            Some(account_observe)
        } else {
            None
        },
        peer_observe: if cfg!(network) {
            Some(peer_observe)
        } else {
            None
        },
    };
    #[cfg(managed)]
    {
        static MANAGED: Managed = Managed {
            base: abi::Descriptor {
                struct_size: size_of::<Managed>() as u32,
                ..TABLE
            },
            egress: [0; 2],
            stage,
            swap,
        };
        ptr::from_ref(&MANAGED.base)
    }
    #[cfg(not(managed))]
    ptr::from_ref(&TABLE)
}

#[cfg(managed)]
static TIMING_COMPANION_FAULT: AtomicUsize = AtomicUsize::new(0);

#[cfg(managed)]
#[unsafe(no_mangle)]
pub extern "C" fn fixture_timing_companion_fault(value: usize) {
    TIMING_COMPANION_FAULT.store(value, Ordering::Release);
}

#[cfg(managed)]
unsafe extern "C" fn prepare_timed_account(
    _: *mut abi::Context,
    config: *const abi::TimedAccountConfig,
    _: *const abi::AccountSecrets,
    out: *mut *mut abi::Account,
) -> abi::Status {
    let prefix = config.cast::<abi::AccountConfig>();
    let complete = size_of::<abi::TimedAccountConfig>();
    if (unsafe { (*prefix).struct_size } as usize) < complete {
        return abi::Status::Invalid;
    }
    // This fixture receives the complete C-layout timed record.
    let interval = unsafe {
        config
            .cast::<u8>()
            .add(size_of::<abi::AccountConfig>())
            .cast::<u32>()
            .read()
    };
    if interval == 0 {
        return abi::Status::Invalid;
    }
    ACCOUNT_TIMING_CAPTURE.store(interval as usize, Ordering::Release);
    unsafe { prepare_account(prefix, out) }
}

#[cfg(managed)]
#[unsafe(no_mangle)]
pub extern "C" fn rptadv_echolink_timing_descriptor_v1() -> *const abi::TimingDescriptor {
    const SIZE: u32 = size_of::<abi::TimingDescriptor>() as u32;
    static VALID: abi::TimingDescriptor = abi::TimingDescriptor {
        struct_size: SIZE,
        abi_version: 1,
        account_prepare_timed: Some(prepare_timed_account),
    };
    static SHORT: abi::TimingDescriptor = abi::TimingDescriptor {
        struct_size: 8,
        ..VALID
    };
    static WRONG_VERSION: abi::TimingDescriptor = abi::TimingDescriptor {
        abi_version: 2,
        ..VALID
    };
    static MISSING_OPERATION: abi::TimingDescriptor = abi::TimingDescriptor {
        account_prepare_timed: None,
        ..VALID
    };
    match TIMING_COMPANION_FAULT.load(Ordering::Acquire) {
        1 => ptr::null(),
        2 => &SHORT,
        3 => &WRONG_VERSION,
        4 => &MISSING_OPERATION,
        5 => ptr::from_ref(&VALID).cast::<u8>().wrapping_add(1).cast(),
        _ => &VALID,
    }
}

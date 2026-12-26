//! Test-only deterministic allocation seams.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    collections::VecDeque,
    ffi::{c_char, c_void},
    mem::size_of,
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicPtr, AtomicUsize, Ordering},
    },
};

pub(crate) mod asl;
pub(crate) mod echo;
#[path = "../../test-support/english.rs"]
pub(crate) mod english;
pub(crate) mod station;

thread_local! {
    pub(crate) static ALLOCATION_COUNT: Cell<Option<usize>> = const { Cell::new(None) };
}

thread_local! { static FAIL_BYTES: Cell<usize> = const { Cell::new(0) }; }
thread_local! {
    pub(crate) static ERROR_LOGS: std::cell::RefCell<Vec<(i32, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Capture product error reporting on its caller thread without invoking system logging.
pub(crate) fn error_log(priority: i32, message: &str) {
    ERROR_LOGS.with_borrow_mut(|logs| logs.push((priority, message.to_owned())));
}

/// Run one exact test in a separate process with an isolated native fixture.
#[cfg(target_os = "linux")]
pub(crate) fn run_native_preload(selector: &str, child_flag: &str, source_code: &str) {
    use std::{env, fs, process::Command};

    let directory =
        env::temp_dir().join(format!("rptadv-native-{}-{child_flag}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let source = directory.join("fixture.c");
    let library = directory.join("fixture.so");
    fs::write(&source, source_code).unwrap();
    let compile = Command::new("cc")
        .args([
            "-std=c11", "-shared", "-fPIC", "-Wall", "-Wextra", "-Werror",
        ])
        .arg(&source)
        .args(["-ldl", "-o"])
        .arg(&library)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let child = Command::new(env::current_exe().unwrap())
        .args(["--exact", selector, "--test-threads=1"])
        .env("LD_PRELOAD", &library)
        .env(child_flag, "1")
        .output()
        .unwrap();
    fs::remove_file(library).unwrap();
    fs::remove_file(source).unwrap();
    fs::remove_dir(directory).unwrap();
    assert!(
        child.status.success()
            && String::from_utf8_lossy(&child.stdout).contains("1 passed; 0 failed"),
        "{}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
}

struct Allocator;

fn reject(bytes: usize) -> bool {
    let _ = ALLOCATION_COUNT.try_with(|slot| {
        if let Some(n) = slot.get() {
            slot.set(Some(n + 1));
        }
    });
    FAIL_BYTES
        .try_with(|slot| {
            if slot.get() == bytes {
                slot.set(0);
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
}

// SAFETY: layouts and live pointers are forwarded unchanged to System. Returning null
// for one selected allocation is explicitly permitted by GlobalAlloc.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if reject(layout.size()) {
            ptr::null_mut()
        } else {
            unsafe { System.alloc(layout) }
        }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, bytes: usize) -> *mut u8 {
        if reject(bytes) {
            ptr::null_mut()
        } else {
            unsafe { System.realloc(pointer, layout, bytes) }
        }
    }
}

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

pub static LIFECYCLE: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub(crate) static REVIEW_CARRIER: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Diagnostics from the exact original caller PCM offered to a real private RF route.
pub(crate) static WATCH_PHONE_PCM: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(crate) static PHONE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_FRESH: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_PERMITTED: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_WIRE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_EVENT_DIGITS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_COMMAND_DIGITS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_MAILBOX_VERIFIED: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_MAILBOX_REJECTED: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_LIVE_SAMPLES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_GAP_CREDIT: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_ROUTE_INSTALLS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHONE_ACCEPTED: AtomicUsize = AtomicUsize::new(0);
pub(crate) static REVIEW_CALLBACKS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static REVIEW_OUTPUT: AtomicUsize = AtomicUsize::new(0);
/// Raw measurements from one registered station's deterministic radio callbacks.
pub(crate) struct ReviewOutput {
    pub pause_tx: std::sync::atomic::AtomicBool,
    pub skipped_tx: AtomicUsize,
    pub missing_tx_frame: std::sync::atomic::AtomicBool,
    pub measure_without_carrier: std::sync::atomic::AtomicBool,
    pub value: AtomicUsize,
    pub keyed: AtomicUsize,
    pub dekeyed: AtomicUsize,
    pub audible: AtomicUsize,
}

static WATCHED_OUTPUTS: std::sync::Mutex<
    std::collections::BTreeMap<String, std::sync::Arc<ReviewOutput>>,
> = std::sync::Mutex::new(std::collections::BTreeMap::new());

pub(crate) fn watch_output(name: &str) -> std::sync::Arc<ReviewOutput> {
    WATCHED_OUTPUTS
        .lock()
        .unwrap()
        .entry(name.to_owned())
        .or_insert_with(|| {
            std::sync::Arc::new(ReviewOutput {
                pause_tx: false.into(),
                skipped_tx: 0.into(),
                missing_tx_frame: false.into(),
                measure_without_carrier: std::sync::atomic::AtomicBool::new(false),
                value: AtomicUsize::new(usize::MAX),
                keyed: AtomicUsize::new(0),
                dekeyed: AtomicUsize::new(0),
                audible: AtomicUsize::new(0),
            })
        })
        .clone()
}

pub static RADIO_DROPS: AtomicUsize = AtomicUsize::new(0);
pub static RADIO_OPENS: AtomicUsize = AtomicUsize::new(0);
pub static RADIO_VAD_MODE: AtomicUsize = AtomicUsize::new(0);
pub static PEER_DROPS: AtomicUsize = AtomicUsize::new(0);
pub static PEER_OPENS: AtomicUsize = AtomicUsize::new(0);
pub static RADIO_OPEN_RESULT: AtomicUsize = AtomicUsize::new(0);
pub static CONTROL_STOP_RESULT: AtomicUsize = AtomicUsize::new(0);
pub static CONTROL_SUBMIT_MODE: AtomicUsize = AtomicUsize::new(0);
pub static CONTROL_REVISION: AtomicPtr<std::sync::atomic::AtomicU64> =
    AtomicPtr::new(ptr::null_mut());
pub static LOCAL_TIME_RESULT: AtomicUsize = AtomicUsize::new(0);
pub static NOTICE_COUNT: AtomicUsize = AtomicUsize::new(0);
pub static SCHEDULER_NOTICES: Mutex<Vec<String>> = Mutex::new(Vec::new());
pub static PEER_DIAL_RESULT: AtomicUsize = AtomicUsize::new(0);
pub static PEER_DIAL_DELAY_MS: AtomicUsize = AtomicUsize::new(0);
/// Fail only the next peer preparation handshake, never active control text.
pub static PEER_PREPARE_TEXT_RESULT: AtomicUsize = AtomicUsize::new(0);
pub static PEER_DIGITS: Mutex<VecDeque<u8>> = Mutex::new(VecDeque::new());
pub static RADIO_READY: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn local_time(
    _: *mut c_void,
    _: i64,
    result: *mut crate::abi::rptadv_local_time_v1,
) -> i32 {
    if LOCAL_TIME_RESULT
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |remaining| {
            remaining.checked_sub(1)
        })
        .is_ok()
    {
        return -1;
    }
    let Some(result) = (unsafe { result.as_mut() }) else {
        return -1;
    };
    result.valid = 1;
    result.year = 2030;
    result.month = 1;
    result.day = 1;
    result.weekday = 2;
    result.hour = 9;
    result.minute = 7;
    result.second = 3;
    0
}
unsafe extern "C" fn notice(_: *mut c_void, _: *const c_char, _: usize, _: u32) {
    NOTICE_COUNT.fetch_add(1, Ordering::Relaxed);
}
unsafe extern "C" fn scheduler_notice(_: *mut c_void, text: *const c_char, length: usize) {
    let bytes = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), length) };
    if let Ok(text) = std::str::from_utf8(bytes) {
        SCHEDULER_NOTICES
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(text.to_owned());
    }
}
unsafe extern "C" fn echo_account_status(
    _: *mut c_void,
    _: *const c_char,
    _: usize,
    sink: crate::abi::rptadv_text_sink_v1,
    context: *mut c_void,
) -> i32 {
    let text = "echo-account fixture-state=online";
    unsafe { sink.unwrap()(context, text.as_ptr().cast(), text.len()) };
    0
}
unsafe extern "C" fn reaper() {}
unsafe extern "C" fn directory_record(
    _: *mut c_void,
    _: *const c_char,
    _: usize,
    remote: *const c_char,
    remote_length: usize,
    sink: crate::abi::rptadv_text_sink_v1,
    context: *mut c_void,
) -> i32 {
    let Some(sink) = sink else {
        return -1;
    };
    let remote = unsafe { std::slice::from_raw_parts(remote.cast::<u8>(), remote_length) };
    let mut destination = b"radio@fixture/".to_vec();
    destination.extend_from_slice(remote);
    destination.extend_from_slice(b",127.0.0.1");
    unsafe { sink(context, destination.as_ptr().cast(), destination.len()) };
    0
}
unsafe extern "C" fn directory_srv(
    _: *mut c_void,
    _: *const c_char,
    _: usize,
    _: crate::abi::rptadv_directory_srv_sink_v1,
    _: *mut c_void,
) -> i32 {
    0
}
unsafe extern "C" fn directory_addresses(
    _: *mut c_void,
    _: *const c_char,
    _: usize,
    _: u16,
    sink: crate::abi::rptadv_text_sink_v1,
    context: *mut c_void,
) -> i32 {
    unsafe { sink.unwrap()(context, c"127.0.0.1".as_ptr(), 9) };
    0
}
unsafe extern "C" fn directory_notice(_: *mut c_void, _: u32) {}
pub(crate) unsafe fn open_radio(name: &str, output: *mut *mut c_void) -> i32 {
    let Some(output) = (unsafe { output.as_mut() }) else {
        return -1;
    };
    if RADIO_OPEN_RESULT.swap(0, Ordering::AcqRel) != 0 {
        *output = ptr::null_mut();
        return -1;
    }
    RADIO_OPENS.fetch_add(1, Ordering::Relaxed);
    *output = Box::into_raw(Box::new(FakeRadio {
        name: name.to_owned(),
        stop: Default::default(),
        thread: None,
    }))
    .cast();
    0
}
unsafe extern "C" fn peer_ready(_: *mut c_void, _: *mut c_void) -> i32 {
    i32::from(
        !PEER_DIGITS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty(),
    )
}
struct FakeRadio {
    name: String,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
pub(crate) unsafe fn radio_name(handle: *mut c_void) -> String {
    unsafe { &*handle.cast::<FakeRadio>() }.name.clone()
}
unsafe extern "C" fn peer_bind_radio(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
    0
}
pub static RADIO_ACTIVATE_RESULT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
unsafe extern "C" fn radio_activate(
    host_context: *mut c_void,
    handle: *mut c_void,
    receive: crate::abi::rptadv_radio_receive_v3,
    receive_context: *mut c_void,
    transmit: crate::abi::rptadv_radio_transmit_v3,
    transmit_context: *mut c_void,
) -> i32 {
    if RADIO_ACTIVATE_RESULT.swap(0, Ordering::AcqRel) != 0 {
        return -1;
    }
    let (Some(receive), Some(transmit)) = (receive, transmit) else {
        return -1;
    };
    let radio = unsafe { &mut *handle.cast::<FakeRadio>() };
    let observed = WATCHED_OUTPUTS.lock().unwrap().get(&radio.name).cloned();
    let stop = radio.stop.clone();
    let contexts = (receive_context as usize, transmit_context as usize);
    let always = !host_context.is_null();
    let phone_clock = observed
        .as_ref()
        .is_some_and(|port| port.measure_without_carrier.load(Ordering::Acquire));
    radio.thread = Some(std::thread::spawn(move || {
        let mut first = 0;
        let mut deadline = std::time::Instant::now();
        while !stop.load(Ordering::Acquire) {
            if always || RADIO_READY.load(Ordering::Acquire) != 0 {
                let carrier = REVIEW_CARRIER.load(Ordering::Acquire);
                let mut backing = [if carrier { 0.3 } else { 0.0 }; 480];
                // The PHONE observer models the real station's 48 kHz clock. The smaller
                // callback used by hardware lifecycle fixtures deliberately has no media pace.
                let count: u32 = if phone_clock { 480 } else { 8 };
                let samples = &mut backing[..count as usize];
                let mut keyed = 0;
                let mut ctcss_enabled = 0;
                unsafe {
                    receive(
                        contexts.0 as *mut c_void,
                        &receive_metadata(carrier, first, count).v1,
                        samples.as_mut_ptr(),
                        count,
                    );
                    first += u64::from(count);
                    if let Some(output) = &observed
                        && output.pause_tx.load(Ordering::Acquire)
                    {
                        output.skipped_tx.fetch_add(1, Ordering::Release);
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        continue;
                    }
                    let frames = if observed
                        .as_ref()
                        .is_some_and(|o| o.missing_tx_frame.load(Ordering::Acquire))
                    {
                        0
                    } else {
                        count
                    };
                    transmit(
                        contexts.1 as *mut c_void,
                        samples.as_mut_ptr(),
                        frames,
                        &mut keyed,
                        &mut ctcss_enabled,
                    );
                    if carrier
                        || observed.as_ref().is_some_and(|port| {
                            port.measure_without_carrier.load(Ordering::Acquire)
                        })
                    {
                        let output = usize::from(keyed != 0)
                            | (usize::from(samples.iter().any(|v| v.abs() > 0.01)) << 1);
                        if let Some(observed) = &observed {
                            if output & 2 != 0 {
                                observed.audible.fetch_add(1, Ordering::AcqRel);
                            }
                            if keyed != 0 {
                                &observed.keyed
                            } else {
                                &observed.dekeyed
                            }
                            .fetch_add(1, Ordering::AcqRel);
                            observed.value.store(output, Ordering::Release);
                        }
                        if carrier {
                            REVIEW_OUTPUT.store(output, Ordering::Release);
                            REVIEW_CALLBACKS.fetch_add(1, Ordering::Release);
                        }
                    }
                }
            }
            if phone_clock {
                deadline += std::time::Duration::from_millis(10);
                std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }));
    0
}
unsafe extern "C" fn radio_destroy(_: *mut c_void, handle: *mut c_void) {
    if !handle.is_null() {
        let mut radio = unsafe { Box::from_raw(handle.cast::<FakeRadio>()) };
        radio.stop.store(true, Ordering::Release);
        if let Some(thread) = radio.thread.take() {
            thread.join().unwrap();
        }
        RADIO_DROPS.fetch_add(1, Ordering::Relaxed);
    }
}
unsafe extern "C" fn peer_dial(
    _: *mut c_void,
    _: *const c_char,
    _: usize,
    _: *const c_char,
    _: usize,
    _: usize,
    current: crate::abi::rptadv_current_v1,
    context: *mut c_void,
    output: *mut *mut c_void,
) -> i32 {
    let Some(output) = (unsafe { output.as_mut() }) else {
        return -1;
    };
    if PEER_DIAL_RESULT.swap(0, Ordering::AcqRel) != 0 {
        *output = ptr::null_mut();
        return -1;
    }
    let delay = PEER_DIAL_DELAY_MS.swap(0, Ordering::AcqRel);
    if delay != 0 {
        std::thread::sleep(std::time::Duration::from_millis(delay as u64));
    }
    if current.is_none_or(|current| unsafe { current(context) } == 0) {
        return -1;
    }
    *output = peer();
    0
}
unsafe extern "C" fn peer_rate(_: *mut c_void, _: *const c_void) -> u32 {
    8000
}
unsafe extern "C" fn peer_read(
    _: *mut c_void,
    _: *mut c_void,
    event: crate::abi::rptadv_peer_event_v1,
    context: *mut c_void,
) -> i32 {
    if let Some(event) = event {
        if let Some(digit) = PEER_DIGITS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()
        {
            unsafe { event(context, 2, ptr::from_ref(&digit).cast(), 1) };
        } else {
            let samples = [0.25_f32; 4];
            unsafe { event(context, 3, samples.as_ptr().cast(), samples.len()) };
        }
    }
    0
}
unsafe extern "C" fn send_text(
    _: *mut c_void,
    _: *mut c_void,
    text: *const c_char,
    length: usize,
) -> i32 {
    // SAFETY: PeerIo supplies a borrowed CStr's initialized bytes for this call.
    let text = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), length) };
    if text == b"!NEWKEY1!" {
        -(PEER_PREPARE_TEXT_RESULT.swap(0, Ordering::AcqRel) as i32)
    } else {
        0
    }
}
unsafe extern "C" fn send_digit(_: *mut c_void, _: *mut c_void, _: u8) -> i32 {
    0
}
unsafe extern "C" fn write(_: *mut c_void, _: *mut c_void, _: *const f32, _: usize) -> i32 {
    0
}
unsafe extern "C" fn peer_destroy(_: *mut c_void, handle: *mut c_void) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle.cast::<u8>())) };
        PEER_DROPS.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn site_bind(
    _: *mut c_void,
    _: *mut c_void,
    _: u32,
    _: *const crate::abi::UrpAstSiteBinding,
) -> i32 {
    -1
}
unsafe extern "C" fn site_publish(
    _: *mut c_void,
    _: *mut c_void,
    _: u32,
    _: *const crate::abi::UrpAstSiteRequest,
) -> i32 {
    -1
}
unsafe extern "C" fn site_snapshot(
    _: *mut c_void,
    _: *mut c_void,
    _: u32,
    _: *mut crate::abi::UrpAstSiteSnapshot,
) -> i32 {
    -1
}

pub fn incoming_request(
    local: *const c_char,
    local_length: usize,
    remote: *const c_char,
    remote_length: usize,
    source: *const c_char,
    source_length: usize,
) -> crate::abi::rptadv_incoming_peer_v1 {
    crate::abi::rptadv_incoming_peer_v1 {
        struct_size: size_of::<crate::abi::rptadv_incoming_peer_v1>() as u32,
        abi_version: 1,
        protocol: 1,
        local: crate::abi::rptadv_peer_bytes_v1 {
            data: local.cast(),
            length: local_length,
        },
        remote: crate::abi::rptadv_peer_bytes_v1 {
            data: remote.cast(),
            length: remote_length,
        },
        source: crate::abi::rptadv_peer_bytes_v1 {
            data: source.cast(),
            length: source_length,
        },
    }
}

pub unsafe extern "C" fn peer_info(
    _: *mut c_void,
    _: *const c_void,
    output: *mut crate::abi::rptadv_peer_info_v1,
) -> i32 {
    let output = unsafe { &mut *output };
    *output = crate::abi::rptadv_peer_info_v1 {
        struct_size: size_of::<crate::abi::rptadv_peer_info_v1>() as u32,
        abi_version: 1,
        protocol: 1,
        capabilities: 12,
        account_generation: 0,
        qso_generation: 0,
        provider_account: crate::abi::rptadv_peer_bytes_v1 {
            data: ptr::null(),
            length: 0,
        },
        remote: crate::abi::rptadv_peer_bytes_v1 {
            data: b"2000".as_ptr(),
            length: 4,
        },
        callsign: crate::abi::rptadv_peer_bytes_v1 {
            data: ptr::null(),
            length: 0,
        },
        local: crate::abi::rptadv_peer_bytes_v1 {
            data: b"1000".as_ptr(),
            length: 4,
        },
    };
    0
}

static mut HOST: crate::abi::rptadv_host_services_v11 = crate::abi::rptadv_host_services_v11 {
    struct_size: size_of::<crate::abi::rptadv_host_services_v11>() as u32,
    abi_version: 11,
    capability: *b"rptadv.hst11\0\0\0\0",
    context: ptr::null_mut(),
    local_time: Some(local_time),
    command_notice: Some(notice),
    reaper_acquire: Some(reaper),
    reaper_release: Some(reaper),
    directory_record: Some(directory_record),
    directory_srv: Some(directory_srv),
    directory_addresses: Some(directory_addresses),
    directory_notice: Some(directory_notice),
    radio_activate: Some(radio_activate),
    radio_destroy: Some(radio_destroy),
    radio_site_bind: Some(site_bind),
    radio_site_publish: Some(site_publish),
    radio_site_snapshot: Some(site_snapshot),
    peer_dial: Some(peer_dial),
    peer_bind_radio: Some(peer_bind_radio),
    peer_rate: Some(peer_rate),
    peer_ready: Some(peer_ready),
    peer_read: Some(peer_read),
    peer_send_text: Some(send_text),
    peer_send_digit: Some(send_digit),
    peer_write: Some(write),
    peer_destroy: Some(peer_destroy),
    peer_step_attach: None,
    peer_step_stop: None,
    peer_step_detach: None,
    peer_observe: None,
    peer_prepare_audio: None,
    peer_reset_encoder: None,
    peer_send_prepared: None,
    peer_elapsed_ms: None,
    peer_step_wake: None,
    peer_set_deadline: None,
    scheduler_notice: Some(scheduler_notice),
    peer_info: Some(peer_info),
    peer_read_source: None,
    peer_send_human_text: None,
    echo_account_status: Some(echo_account_status),
    radio_control: Some(radio_control),
    radio_update: Some(station::finish),
    radio_metadata_bind: None,
    radio_service: None,
    radio_quiesce: None,
    radio_remote_submit: None,
    radio_ready: None,
    station_binding: &station::BINDING.0,
    phone_provider: std::ptr::null(),
    asl_provider: std::ptr::null(),
    managed_echo_provider: std::ptr::null(),
};

pub fn host_descriptor() -> *const crate::abi::rptadv_host_services_v11 {
    &raw const HOST
}

pub fn peer() -> *mut c_void {
    PEER_OPENS.fetch_add(1, Ordering::Relaxed);
    Box::into_raw(Box::new(0_u8)).cast()
}

pub unsafe fn release_peer(handle: *mut c_void) {
    unsafe { peer_destroy(ptr::null_mut(), handle) };
}

unsafe extern "C" fn control_open(_: *const c_char, _: usize) -> *mut c_void {
    ptr::dangling_mut::<u8>().cast()
}
unsafe extern "C" fn control_submit(
    _: *mut c_void,
    task: crate::abi::rptadv_control_task_v1,
) -> i32 {
    match CONTROL_SUBMIT_MODE.swap(0, Ordering::AcqRel) {
        1 => return -1,
        2 => {
            unsafe { task.release.unwrap()(task.context) };
            return 0;
        }
        3 => {
            let revision = CONTROL_REVISION.swap(ptr::null_mut(), Ordering::AcqRel);
            if !revision.is_null() {
                unsafe { &*revision }.fetch_add(1, Ordering::AcqRel);
            }
        }
        _ => {}
    }
    unsafe {
        task.run.unwrap()(task.context);
        task.release.unwrap()(task.context);
    }
    0
}
unsafe extern "C" fn control_stop(_: *mut c_void) -> i32 {
    CONTROL_STOP_RESULT.swap(0, Ordering::AcqRel) as i32
}
unsafe extern "C" fn control_close(_: *mut c_void) -> i32 {
    0
}
static mut CONTROL: crate::abi::rptadv_control_descriptor_v1 =
    crate::abi::rptadv_control_descriptor_v1 {
        abi_version: 1,
        struct_size: size_of::<crate::abi::rptadv_control_descriptor_v1>(),
        capability: c"rptadv.control".as_ptr(),
        open: Some(control_open),
        submit: Some(control_submit),
        stop_and_drain: Some(control_stop),
        close: Some(control_close),
    };

pub fn control_descriptor() -> *const crate::abi::rptadv_control_descriptor_v1 {
    &raw const CONTROL
}

/// Arm one selected allocation on the current test-owned thread. Consumption
/// clears the fault; terminating that thread also discards its thread-local state.
pub(crate) fn fail_next_allocation(bytes: usize) {
    assert_ne!(bytes, 0);
    assert_eq!(FAIL_BYTES.replace(bytes), 0);
}

pub fn fail_allocation<T>(bytes: usize, operation: impl FnOnce() -> T) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            FAIL_BYTES.set(0);
        }
    }
    fail_next_allocation(bytes);
    let _clear = Clear;
    let result = operation();
    assert_eq!(FAIL_BYTES.get(), 0, "selected allocation was not reached");
    result
}

#[test]
fn peer_prepare_failure_is_not_consumed_by_worker_text() {
    let _serial = LIFECYCLE.lock().unwrap_or_else(|error| error.into_inner());
    PEER_PREPARE_TEXT_RESULT.store(1, Ordering::Release);
    for (text, expected) in [
        (c"!IAXKEY! 1 1 0 0", 0),
        (c"!NEWKEY1!", -1),
        (c"!NEWKEY1!", 0),
    ] {
        assert_eq!(
            unsafe {
                send_text(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    text.as_ptr(),
                    text.to_bytes().len(),
                )
            },
            expected
        );
    }
}

/// Source metadata with the serial fixture-selected receive policy.
pub(crate) fn receive_metadata(
    receiving: bool,
    first: u64,
    count: u32,
) -> crate::abi::UrpNativeReceiveMetadataV2 {
    let mode = RADIO_VAD_MODE.load(Ordering::Acquire) as u32;
    crate::abi::UrpNativeReceiveMetadataV2 {
        v1: crate::abi::UrpNativeReceiveMetadata {
            struct_size: std::mem::size_of::<crate::abi::UrpNativeReceiveMetadataV2>() as u32,
            abi_version: crate::abi::URP_NATIVE_RECEIVE_METADATA_V2_ABI_VERSION,
            generation_id: 1,
            first_sample_index: first,
            frame_count: count,
            raw_receiver_keyed: u32::from(receiving),
            receiver_keyed: u32::from(receiving),
            vad_mode: mode,
            rf_burst_id: if mode != 0 && receiving { 1 } else { 0 },
            vad_voice_sample_index: if mode != 0 && receiving {
                first
            } else {
                u64::MAX
            },
            vad_preroll_frames: if mode == 0 { 0 } else { 7680 },
            vad_voice_active: 0,
            vad_score: 0.0,
            status: 0,
        },
        carrier_active: u32::from(receiving),
        subaudible_active: 0,
        ctcss_decode_index: -1,
        dcs_valid: 0,
    }
}

unsafe extern "C" fn radio_control(
    _: *mut c_void,
    _: *mut c_void,
    request: *mut crate::abi::rptadv_radio_control_v1,
    _: crate::abi::rptadv_text_sink_v1,
    _: *mut c_void,
) -> i32 {
    // SAFETY: test clients retain their complete scalar-only request through this call.
    let request = unsafe { &mut *request };
    if request.operation != 7 {
        return -7;
    }
    let mode = RADIO_VAD_MODE.load(Ordering::Acquire) as i64;
    request.command.value = mode;
    request.command.flags = if mode == 0 { 0 } else { 7680 };
    0
}
std::thread_local! {
    pub(crate) static SITE_RESUME_VISIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

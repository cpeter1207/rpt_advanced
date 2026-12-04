//! Physical maintenance retains its lease while controller generations drain.

use super::*;

#[derive(Default)]
pub(super) struct Calls {
    handle: Option<usize>,
    operations: Vec<u32>,
    replies: std::collections::VecDeque<i32>,
    unsupported: usize,
}

unsafe fn record(context: *mut c_void, radio: *mut c_void, operation: u32) -> bool {
    // SAFETY: the test retains this shared fixture until host destruction.
    let mut calls = unsafe { &*context.cast::<Mutex<Calls>>() }.lock().unwrap();
    if radio.is_null() || *calls.handle.get_or_insert(radio as usize) != radio as usize {
        return false;
    }
    calls.operations.push(operation);
    true
}

unsafe fn reply(context: *mut c_void) -> i32 {
    // SAFETY: the test retains this tracker until all host operations have completed.
    unsafe { &*context.cast::<Mutex<Calls>>() }
        .lock()
        .unwrap()
        .replies
        .pop_front()
        .unwrap_or(0)
}

unsafe extern "C" fn update(context: *mut c_void, radio: *mut c_void, phase: u32) -> i32 {
    // SAFETY: the unique host control owner serializes these fixture calls.
    if matches!(phase, 1 | 2) && unsafe { record(context, radio, 10 + phase) } {
        // SAFETY: record validated the live tracker for this native call.
        unsafe { reply(context) }
    } else {
        -1
    }
}

unsafe extern "C" fn maintenance(
    context: *mut c_void,
    radio: *mut c_void,
    request: *mut abi::rptadv_radio_control_v1,
    sink: abi::rptadv_text_sink_v1,
    sink_context: *mut c_void,
) -> i32 {
    // SAFETY: Host supplies its complete exclusive typed request.
    let request = unsafe { &mut *request };
    if request.operation == 7 {
        request.command.value = 0;
        request.command.flags = 0;
        return 0;
    }
    // SAFETY: this shared tracker remains retained through the synchronous call.
    if !unsafe { record(context, radio, request.operation) } {
        return -1;
    }
    if request.operation == 2 {
        request.command.value = 333;
    }
    if let Some(sink) = sink {
        // SAFETY: this static text is borrowed only during the callback.
        unsafe { sink(sink_context, c"physical=ready\n".as_ptr(), 15) };
    }
    0
}

unsafe extern "C" fn stage(context: *mut c_void, radio: *mut c_void, plan: *const c_void) -> i32 {
    // SAFETY: fixture::station creates a boxed port UUID string for each borrowed plan.
    let Some(owner) = (unsafe { plan.cast::<String>().as_ref() }) else {
        return -1;
    };
    if radio.is_null() || unsafe { crate::fixture::radio_name(radio) } != *owner {
        return -1;
    }
    if owner == SECOND_LOCAL {
        unsafe { &*context.cast::<Mutex<Calls>>() }
            .lock()
            .unwrap()
            .unsupported += 1;
        return 1;
    }
    if owner == LOCAL && unsafe { record(context, radio, 10) } {
        // SAFETY: record validated the live tracker for this native call.
        unsafe { reply(context) }
    } else {
        -1
    }
}

pub(super) fn tracked_services(calls: &Mutex<Calls>) -> HostServices {
    let mut table = service_table();
    table.context = ptr::from_ref(calls).cast_mut().cast();
    let mut binding = station::BINDING.0;
    binding.stage_update = Some(stage);
    table.station_binding = Box::leak(Box::new(binding));
    table.radio_update = Some(update);
    table.radio_control = Some(maintenance);
    // SAFETY: tests retain their boxed tracker beyond all radio owners; both tables are static.
    unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap()
}

fn device_counts() -> (usize, usize) {
    use std::sync::atomic::Ordering;
    (
        crate::fixture::RADIO_OPENS.load(Ordering::Relaxed),
        crate::fixture::RADIO_DROPS.load(Ordering::Relaxed),
    )
}

fn physical_query(host: &Host, operation: u32) {
    // Exercise the serialized physical worker. The native-maintenance-session HTTP case
    // covers grant ownership, stale requests, and clearing keyed/tone state on disconnect.
    let lease = &host
        .leases
        .iter()
        .find(|(owner, _)| owner == LOCAL)
        .unwrap()
        .1;
    let mut lease = lease.lock().unwrap();
    assert!(!lease.quiesced && !lease.quiescing);
    // SAFETY: the complete initialized request contains scalar fields and nullable pointers.
    let mut request: abi::rptadv_radio_control_v1 = unsafe { std::mem::zeroed() };
    request.struct_size = std::mem::size_of_val(&request) as u32;
    request.abi_version = 1;
    request.operation = operation;
    request.command.struct_size = std::mem::size_of_val(&request.command) as u32;
    request.command.abi_version = 1;
    request.command.command = abi::URP_AST_COMMAND_GET_MIXER;
    request.command.target = abi::URP_AST_MIXER_RECEIVE;
    assert_eq!(
        lease
            .worker
            .as_mut()
            .unwrap()
            .maintenance(&mut request)
            .unwrap(),
        "physical=ready\n"
    );
    if operation == 2 {
        assert_eq!(request.command.value, 333);
    }
}

#[test]
fn physical_status_mixer_and_cleanup_keep_the_live_lease_during_controller_retirement() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let calls = Box::new(Mutex::new(Calls::default()));
    let mut host = Host::fixture_start(
        configuration("usb", &[]),
        media(),
        tracked_services(&calls),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let held = host.runtime.node(LOCAL).unwrap().work().unwrap();
    let before = device_counts();
    let mut adoption = host
        .fixture_begin_reload(
            configuration("usb", &[(Kind::RxAudio, "", json!({"output_gain_db":-6}))]),
            clock(),
        )
        .unwrap();
    pump_until(&mut host, |host| {
        host.runtime.status(10)[0].1.retiring == Some(held.id())
    });
    for op in [1, 2, 4] {
        physical_query(&host, op);
        assert_eq!(host.runtime.status(10)[0].1.retiring, Some(held.id()));
    }
    assert_eq!(
        calls.lock().unwrap().operations,
        [abi::RPTADV_RADIO_CONTROL_BIND_FEEDBACK, 10, 11, 1, 2, 4]
    );
    assert_eq!(device_counts(), before);
    drop(held);
    pump_until(&mut host, |host| {
        adoption.poll(host, clock()).unwrap() && host.runtime.status(10)[0].1.retiring.is_none()
    });
    let lease = host
        .leases
        .iter()
        .find(|(owner, _)| owner == LOCAL)
        .unwrap()
        .1
        .clone();
    {
        let mut lease = lease.lock().unwrap();
        assert!(lease.quiesce());
        assert!(lease.worker.is_none());
    }
    assert!(host.fixture_stop(20));
}

#[test]
fn unsupported_physical_update_uses_handoff_and_later_failure_aborts_the_retained_radio() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let calls = Box::new(Mutex::new(Calls::default()));
    let ports = [
        (LOCAL, "1000", "usb", json!({})),
        (SECOND_LOCAL, "2000", "usb2", json!({})),
    ];
    let source = stations(&ports, &[]);
    let previous = Arc::clone(source.runtime());
    let mut host = Host::fixture_start(
        source,
        media(),
        tracked_services(&calls),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let revision = host.runtime.revision();
    let (opens, drops) = device_counts();
    let changes = [
        (LOCAL, Kind::RxAudio, "", json!({"output_gain_db":-6})),
        (
            SECOND_LOCAL,
            Kind::RxAudio,
            "",
            json!({"output_gain_db":-9}),
        ),
    ];
    crate::fixture::RADIO_OPEN_RESULT.store(1, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        host.fixture_reload(stations(&ports, &changes), clock()),
        Err(RuntimeError::Device)
    );
    assert_eq!(host.runtime.revision(), revision);
    assert!(Arc::ptr_eq(
        host.runtime.modular_configuration().unwrap(),
        &previous
    ));
    physical_query(&host, 1);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.unsupported, 1);
    assert_eq!(
        calls.operations,
        [abi::RPTADV_RADIO_CONTROL_BIND_FEEDBACK, 10, 12, 1]
    );
    drop(calls);
    // The unsupported station was closed and restored after its new open failed.
    // The first station used its staged reverse on the same live handle.
    assert_eq!(device_counts(), (opens + 1, drops + 1));
    assert!(host.fixture_stop(20));
}

#[test]
fn radio_preview_uses_only_the_retained_station_and_restores_the_saved_binding() {
    use crate::host::preview::Progress;
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let calls = Box::new(Mutex::new(Calls::default()));
    let mut host = Host::fixture_start(
        configuration("usb", &[]),
        media(),
        tracked_services(&calls),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let port = LOCAL.parse().unwrap();
    let revision = host.radio_preparation.revision.clone().unwrap();
    let generation = host
        .runtime
        .node(LOCAL)
        .unwrap()
        .command_work()
        .unwrap()
        .id();
    let before = device_counts();
    let candidate = configuration("usb", &[(Kind::RxAudio, "", json!({"output_gain_db":-6}))]);
    let controller_only = configuration("usb", &[(Kind::RxAudio, "", json!({"enabled":false}))]);
    assert!(matches!(
        host.begin_radio_preview(
            port,
            revision.clone(),
            generation + 1,
            Some(candidate.runtime())
        ),
        Err(RuntimeError::Busy)
    ));
    assert!(matches!(
        host.begin_radio_preview(
            port,
            revision.clone(),
            generation,
            Some(controller_only.runtime())
        ),
        Err(RuntimeError::Rejected)
    ));
    let ticket = host
        .begin_radio_preview(
            port,
            revision.clone(),
            generation,
            Some(candidate.runtime()),
        )
        .unwrap()
        .unwrap();
    {
        let mut trace = calls.lock().unwrap();
        trace.operations.clear();
        trace.replies.extend([2, 0, 2, 0]);
    }
    assert_eq!(
        host.poll_radio_preview(&ticket, false).unwrap(),
        Progress::Pending
    );
    assert_eq!(
        host.poll_radio_preview(&ticket, false).unwrap(),
        Progress::Pending
    );
    assert_eq!(
        host.poll_radio_preview(&ticket, false).unwrap(),
        Progress::Complete
    );
    assert!(matches!(
        host.stage_radio_plans(candidate.runtime()),
        Err(RuntimeError::Busy)
    ));
    let ticket = host
        .begin_radio_preview(port, revision.clone(), generation, None)
        .unwrap()
        .unwrap();
    // Rejecting a handoff leaves the already applied preview intact and retries on the same owner.
    calls.lock().unwrap().replies.push_back(1);
    assert_eq!(
        host.poll_radio_preview(&ticket, false).unwrap(),
        Progress::Handoff
    );
    let superseded = ticket;
    let ticket = host
        .begin_radio_preview(port, revision.clone(), generation, None)
        .unwrap()
        .unwrap();
    assert!(matches!(
        host.poll_radio_preview(&superseded, true),
        Err(RuntimeError::Busy)
    ));
    // Partial adoption followed by an explicit reversal does not clear the prior effective tuning.
    calls.lock().unwrap().replies.extend([-7, 2, 0]);
    assert!(host.poll_radio_preview(&ticket, false).is_err());
    assert_eq!(
        host.poll_radio_preview(&ticket, true).unwrap(),
        Progress::Pending
    );
    assert_eq!(
        host.poll_radio_preview(&ticket, true).unwrap(),
        Progress::Complete
    );
    let ticket = host
        .begin_radio_preview(port, revision.clone(), generation, None)
        .unwrap()
        .unwrap();
    assert_eq!(
        host.poll_radio_preview(&ticket, false).unwrap(),
        Progress::Complete
    );
    assert!(
        host.begin_radio_preview(port, revision.clone(), generation, None)
            .unwrap()
            .is_none()
    );
    assert!(host.modular_revision_matches(&revision));
    assert_eq!(device_counts(), before);
    assert_eq!(
        calls.lock().unwrap().operations,
        [10, 10, 11, 11, 10, 10, 12, 12, 10, 11]
    );
    assert!(host.fixture_stop(20));
}

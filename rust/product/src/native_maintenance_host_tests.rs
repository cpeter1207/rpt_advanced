//! Physical maintenance retains its lease while controller generations drain.

use super::*;

#[derive(Default)]
pub(super) struct Calls {
    handle: Option<usize>,
    operations: Vec<u32>,
    replies: std::collections::VecDeque<i32>,
    unsupported: usize,
    quiesce_pending: bool,
    hold_quiescence: bool,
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

unsafe extern "C" fn quiesce(context: *mut c_void, _: *mut c_void) -> i32 {
    // SAFETY: the test retains the shared tracker until radio destruction.
    let mut calls = unsafe { &*context.cast::<Mutex<Calls>>() }.lock().unwrap();
    i32::from(calls.hold_quiescence || std::mem::take(&mut calls.quiesce_pending))
}

pub(super) fn tracked_services(calls: &Mutex<Calls>) -> HostServices {
    let mut table = service_table();
    table.context = ptr::from_ref(calls).cast_mut().cast();
    let mut binding = station::BINDING.0;
    binding.stage_update = Some(stage);
    table.station_binding = Box::leak(Box::new(binding));
    table.radio_update = Some(update);
    table.radio_control = Some(maintenance);
    table.radio_quiesce = Some(quiesce);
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

impl Host {
    pub(crate) fn fixture_check_maintenance_after_device_close(
        &mut self,
        grant: Arc<crate::management::maintenance::Grant>,
    ) {
        use crate::management::Effect;
        use rpt_advanced_core::command_language::{MaintenanceAction, MixerTarget};

        let name = grant.port.to_string();
        let (_, lease) = self.leases.iter().find(|(port, _)| *port == name).unwrap();
        let lease = Arc::clone(lease);
        {
            let live = lease.lock().unwrap();
            assert!(live.worker.is_some());
            assert!(live.maintenance.is_none());
        }
        Device {
            name: name.clone(),
            lease: Arc::clone(&lease),
            services: self.services,
        }
        .close();
        {
            let closed = lease.lock().unwrap();
            assert!(!closed.quiesced && !closed.quiescing && closed.worker.is_none());
            assert!(!closed.binding.preview.occupied());
        }
        assert!(grant.gate.get().is_some());
        assert!(grant.valid());
        assert!(self.modular_revision_matches(&grant.revision));
        assert_eq!(self.handoff_owner(&name), Some(grant.generation));
        assert!(matches!(
            self.execute_maintenance(grant, MaintenanceAction::GetMixer(MixerTarget::Receive)),
            Effect::Rejected
        ));
    }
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
fn commissioning_handoff_releases_and_restores_the_same_saved_station() {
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
    let id = LOCAL.parse().unwrap();
    let session = "5c9bc062-0a2f-4aec-b769-669d05dacc84".parse().unwrap();
    let saved = host
        .runtime
        .modular_configuration()
        .unwrap()
        .radio
        .port(id)
        .unwrap()
        .clone();
    let device = host
        .leases
        .iter()
        .find(|(name, _)| name == LOCAL)
        .unwrap()
        .1
        .clone();
    let before = device_counts();
    calls.lock().unwrap().quiesce_pending = true;
    assert_eq!(
        host.suspend_setup_port(session, &saved),
        Err(RuntimeError::Busy)
    );
    assert!(device.lock().unwrap().worker.is_some());
    assert_eq!(host.suspend_setup_port(id, &saved), Err(RuntimeError::Busy));
    host.suspend_setup_port(session, &saved).unwrap();
    assert!(device.lock().unwrap().worker.is_none());
    assert_eq!(device_counts(), (before.0, before.1 + 1));
    host.resume_setup_port().unwrap();
    host.resume_setup_port().unwrap();
    assert!(device.lock().unwrap().worker.is_some());
    assert_eq!(device_counts(), (before.0 + 1, before.1 + 1));
    assert_eq!(
        host.runtime.modular_configuration().unwrap().radio.port(id),
        Some(&saved)
    );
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
    let installed = host
        .runtime
        .modular_configuration()
        .unwrap()
        .radio
        .port(port)
        .unwrap()
        .clone();
    let wizard = "7584b98b-85e8-4732-9938-bba123e25b1c".parse().unwrap();
    assert!(matches!(
        host.suspend_setup_port(wizard, &installed),
        Err(RuntimeError::Rejected)
    ));
    assert!(host.suspended_setup_port.is_none());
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

#[test]
fn effective_preview_recovery_restores_same_station_before_durable_adoption() {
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
    let inputs = host.radio_preparation.inputs.clone().unwrap();
    let generation = host.handoff_owner(LOCAL).unwrap();
    let counts = device_counts();
    let open_preview = |host: &mut Host, candidate| {
        host.begin_radio_preview(port, revision.clone(), generation, candidate)
    };
    let same = configuration("usb", &[]);
    let disabled = stations(&[(LOCAL, "1000", "usb", json!({"enabled":false}))], &[]);
    let link_dsp = configuration("usb", &[(Kind::PeerAudio, "", json!({"input_gain_db":-6}))]);
    let dtmf_gain = configuration(
        "usb",
        &[(Kind::RxSignaling, "", json!({"dtmf":{"gain_db":6}}))],
    );
    let preview = configuration(
        "usb",
        &[
            (Kind::RxAudio, "", json!({"output_gain_db":-6})),
            (Kind::RxSignaling, "", json!({"dtmf":{"gain_db":0}})),
        ],
    );
    calls.lock().unwrap().operations.clear();
    assert!(
        open_preview(&mut host, Some(same.runtime()))
            .unwrap()
            .is_none()
    );
    for rejected in [&disabled, &link_dsp, &dtmf_gain] {
        assert!(matches!(
            open_preview(&mut host, Some(rejected.runtime())),
            Err(RuntimeError::Rejected)
        ));
    }

    let staged = host.stage_radio_plans(preview.runtime()).unwrap();
    assert!(matches!(
        open_preview(&mut host, Some(preview.runtime())),
        Err(RuntimeError::Busy)
    ));
    drop(staged);
    let preview = open_preview(&mut host, Some(preview.runtime()))
        .unwrap()
        .unwrap();
    assert!(matches!(
        open_preview(&mut host, None),
        Err(RuntimeError::Busy)
    ));
    assert!(matches!(
        host.stage_radio_plans(disabled.runtime()),
        Err(RuntimeError::Busy)
    ));
    assert!(calls.lock().unwrap().operations.is_empty());
    assert_eq!(
        host.poll_radio_preview(&preview, false).unwrap(),
        Progress::Complete
    );
    assert!(host.modular_revision_matches(&revision));

    assert!(matches!(
        host.stage_radio_plans(disabled.runtime()),
        Err(RuntimeError::Busy)
    ));

    // A committed volatile preview needs a new restore on its retained physical owner.
    let (restore, reverse) = host.next_preview_recovery().unwrap().unwrap();
    assert!(!reverse);
    calls.lock().unwrap().replies.extend([2, 0, 2, 0]);
    for expected in [Progress::Pending, Progress::Pending, Progress::Complete] {
        assert_eq!(
            host.poll_radio_preview(&restore, reverse).unwrap(),
            expected
        );
    }
    assert!(host.next_preview_recovery().unwrap().is_none());
    assert_eq!(calls.lock().unwrap().operations, [10, 11, 10, 10, 11, 11]);
    assert_eq!(device_counts(), counts);
    assert!(host.modular_revision_matches(&revision));

    let candidate = configuration("usb", &[(Kind::RxAudio, "", json!({"output_gain_db":-9}))]);
    // Both initial control polls observe a live provider still applying the same-radio edit.
    {
        let mut trace = calls.lock().unwrap();
        trace.operations.clear();
        trace.replies.extend([2, 2]);
    }
    let chosen = Arc::clone(candidate.runtime());
    let mut adoption = host.fixture_begin_reload(candidate, clock()).unwrap();
    assert!(host.runtime.reload_pending());
    assert_eq!(calls.lock().unwrap().operations, [10, 10]);
    assert!(matches!(
        host.observed_configuration(&revision, &inputs),
        Err(RuntimeError::Rejected)
    ));
    pump_until(&mut host, |host| adoption.poll(host, clock()).unwrap());
    let current = host.radio_preparation.revision.clone().unwrap();
    let current_inputs = host.radio_preparation.inputs.clone().unwrap();
    assert_ne!(current, revision);
    assert!(!Arc::ptr_eq(&current_inputs, &inputs));
    assert!(host.modular_revision_matches(&current));
    assert!(Arc::ptr_eq(
        host.runtime.modular_configuration().unwrap(),
        &chosen
    ));
    assert!(matches!(
        host.observed_configuration(&revision, &inputs),
        Err(RuntimeError::Rejected)
    ));
    assert!(matches!(
        host.observed_configuration(&revision, &current_inputs),
        Err(RuntimeError::Rejected)
    ));
    let observed = host
        .observed_configuration(&current, &current_inputs)
        .unwrap();
    assert_eq!(observed.active_revision.as_deref(), Some(current.as_str()));
    assert_eq!(observed.owners[&port], host.handoff_owner(LOCAL).unwrap());
    assert!(matches!(
        host.poll_radio_preview(&preview, false),
        Err(RuntimeError::Busy)
    ));

    // A late reverse cannot write the saved binding back over the newly published one.
    let operations = calls.lock().unwrap().operations.len();
    assert!(matches!(
        host.poll_radio_preview(&preview, true),
        Err(RuntimeError::Restore)
    ));
    assert_eq!(calls.lock().unwrap().operations.len(), operations);
    assert_eq!(device_counts(), counts);

    let lease = Arc::clone(
        &host
            .leases
            .iter()
            .find(|(name, _)| name == LOCAL)
            .unwrap()
            .1,
    );
    let candidate = configuration("usb", &[(Kind::RxAudio, "", json!({"output_gain_db":-12}))]);
    let generation = observed.owners[&port];
    let preview_for_current_owner = |host: &mut Host| {
        host.begin_radio_preview(port, current.clone(), generation, Some(candidate.runtime()))
    };
    let pending = preview_for_current_owner(&mut host).unwrap().unwrap();
    assert!(!lease.lock().unwrap().maintenance_blocked());
    calls.lock().unwrap().quiesce_pending = true;
    {
        let mut lease = lease.lock().unwrap();
        assert!(!lease.quiesce());
        assert!(lease.quiescing && !lease.quiesced && lease.worker.is_some());
        assert!(lease.maintenance_blocked());
    }
    assert_eq!(device_counts(), counts);
    assert!(matches!(
        preview_for_current_owner(&mut host),
        Err(RuntimeError::Busy)
    ));
    assert!(matches!(
        host.poll_radio_preview(&pending, true),
        Err(RuntimeError::Restore)
    ));
    assert_eq!(calls.lock().unwrap().operations.len(), operations);

    {
        let mut lease = lease.lock().unwrap();
        assert!(lease.quiesce());
        assert!(lease.quiesced && !lease.quiescing && lease.worker.is_none());
        assert!(lease.maintenance_blocked());
    }
    assert_eq!(device_counts(), (counts.0, counts.1 + 1));
    assert!(matches!(
        preview_for_current_owner(&mut host),
        Err(RuntimeError::Busy)
    ));
    assert!(matches!(
        host.poll_radio_preview(&preview, true),
        Err(RuntimeError::Restore)
    ));
    assert_eq!(calls.lock().unwrap().operations.len(), operations);
    let mut device = Device {
        name: LOCAL.to_owned(),
        lease: Arc::clone(&lease),
        services: host.services,
    };
    device.close();
    {
        let lease = lease.lock().unwrap();
        assert!(!lease.quiesced && !lease.quiescing && lease.worker.is_none());
        assert!(lease.maintenance_blocked());
    }
    assert!(host.fixture_stop(20));
}

#[test]
fn a_directory_answer_cannot_cross_a_pending_or_published_radio_edit() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let profile = |gain| {
        configuration(
            "usb",
            &[
                (
                    Kind::Allstarlink,
                    "",
                    json!({
                        "lookup_method":"file",
                        "directory_file_contents":"[extnodes]\n4000 = radio@127.0.0.1:4572/4000,127.0.0.1\n"
                    }),
                ),
                (Kind::RxAudio, "", json!({"output_gain_db":gain})),
            ],
        )
    };
    for finish_before_poll in [false, true] {
        let calls = Box::new(Mutex::new(Calls::default()));
        let mut host = Host::fixture_start(
            profile(0),
            media(),
            tracked_services(&calls),
            Instant::now(),
            clock(),
        )
        .unwrap();
        let previous = host.runtime.revision();
        calls.lock().unwrap().replies.extend([2, 2]);
        let mut adoption = host.fixture_begin_reload(profile(-9), clock()).unwrap();
        assert!(host.runtime.reload_pending());
        assert_eq!(host.runtime.revision(), previous);

        let select = operation(LinkAction::Command, "4000");
        assert!(matches!(
            host.command(LOCAL, select.clone(), clock()),
            Ok(LinkEffect::None)
        ));
        let [lookup]: [_; 1] = host.take_target_lookups().try_into().ok().unwrap();
        lookup.resolve(host.services);
        let mut finish = |host: &mut Host| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !adoption.poll(host, clock()).unwrap() {
                assert!(Instant::now() < deadline, "radio adoption did not finish");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        if finish_before_poll {
            finish(&mut host);
            assert_ne!(host.runtime.revision(), previous);
            assert!(host.has_target_selections());
        }
        assert_eq!(host.runtime.reload_pending(), !finish_before_poll);
        host.poll_target_selections(clock()).unwrap();
        assert!(!host.has_target_selections());

        if !finish_before_poll {
            finish(&mut host);
        }
        assert!(matches!(
            host.command(LOCAL, select, clock()),
            Ok(LinkEffect::None)
        ));
        assert_eq!(host.take_target_lookups().len(), 1);
        host.cancel_target_selections();
        assert!(host.fixture_stop(20));
    }
}

#[test]
fn directory_work_can_be_discarded_after_the_runtime_removes_its_port() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for poll in [true, false] {
        let mut host = host();
        assert!(matches!(
            host.command(LOCAL, operation(LinkAction::Command, "4000"), clock()),
            Ok(LinkEffect::None)
        ));
        let lookups = host.take_target_lookups();
        assert_eq!(lookups.len(), 1);

        assert_eq!(host.site_shutdown(20), Ok(true));
        let _ = host.runtime.stop(20);
        assert!(host.runtime.node(LOCAL).is_none());
        assert!(host.has_target_selections());
        if poll {
            host.poll_target_selections(clock()).unwrap();
        } else {
            host.cancel_target_selections();
        }
        assert!(!host.has_target_selections());
        assert!(host.take_site_links().is_empty());
        drop(lookups);
        assert!(host.fixture_stop(22));
    }
}

#[test]
fn retiring_port_drops_key_and_connect_status_before_physical_removal() {
    use crate::management::status::edges::Payload;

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
    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    let (io, ready) = peer(8000);
    host.attach_peer(LOCAL, "2000", Mode::TRANSCEIVE, io, clock())
        .unwrap();
    pump_until(&mut host, |host| {
        host.peers[0].control.status_connected
            && host
                .runtime
                .status(clock().now_ms)
                .iter()
                .all(|(_, status)| status.retiring.is_none())
    });

    // Keep the second transport at admission, before publishing an audio graph.
    // A paused redirect on a published graph would prevent the removal from starting.
    host.runtime.incoming(LOCAL, "4000", true).unwrap();
    let (io, waiting) = peer_with_async(8000, true);
    waiting.lock().unwrap().no_async_thread = true;
    let (_, outbound) = LinkAudioQueue::new(9600, 64).unwrap().into_endpoints();
    let (session, control) = PeerSession::prepare(io, outbound, "1000", "4000", true).unwrap();
    assert!(host.peer_io.attach(session).is_ok());
    assert!(!control.status_connected);
    let connection = control.connection_generation();
    host.peers.push(PeerOwner {
        superseded: false,
        local: LOCAL.into(),
        remote: "4000".into(),
        mode: Mode::TRANSCEIVE,
        group: None,
        announced: false,
        control,
    });

    ready.lock().unwrap().input.extend([
        Input::Text(b"!NEWKEY!"),
        Input::RadioKey,
        Input::RadioKey,
    ]);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !ready.lock().unwrap().input.is_empty()
        || host.peers[0].control.receive_status_key() != Some(true)
    {
        assert!(Instant::now() < deadline, "provider did not read the key");
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = host.status_edges.drain();

    // Keep the physical handoff pending until both status receipts are read.
    calls.lock().unwrap().hold_quiescence = true;
    let adoption = host.fixture_begin_reload(stations(&[], &[]), clock());
    calls.lock().unwrap().hold_quiescence = false;
    let mut adoption = adoption.unwrap();
    assert!(host.runtime.reload_pending());
    assert!(host.runtime.node(LOCAL).unwrap().command_work().is_none());

    host.collect_peer_status_edges();
    assert!(host.peers[0].control.take_receive_status_edge().is_none());
    host.peer_status_connected(LOCAL, connection, 11);
    assert!(host.peers[1].control.status_connected);
    let (lost, edges) = host.status_edges.drain();
    assert!(!lost);
    assert!(
        edges
            .iter()
            .all(|edge| !matches!(edge.payload, Payload::Peer { .. }))
    );

    pump_until(&mut host, |host| adoption.poll(host, clock()).unwrap());
    assert!(host.runtime.node(LOCAL).is_none());
    assert!(host.fixture_stop(20));
    assert_eq!(ready.lock().unwrap().drops, 1);
    assert_eq!(waiting.lock().unwrap().drops, 1);
}

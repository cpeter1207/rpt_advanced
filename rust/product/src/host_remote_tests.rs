use super::*;
use rpt_advanced_core::remote_base_command::{DecimalValue, RemoteCommand};
use std::cell::Cell;

thread_local! { static READY: Cell<bool> = const { Cell::new(false) }; static SOURCE: Cell<u32> = const { Cell::new(0) }; static DESTROYED: Cell<u32> = const { Cell::new(0) }; static MODE: Cell<i32> = const { Cell::new(0) }; static EXPECTED_FLAGS: Cell<u32> = const { Cell::new(1) }; }
thread_local! {
    static EXPECT_STATUS: Cell<bool> = const { Cell::new(false) };
    static STATUS_REQUESTS: Cell<usize> = const { Cell::new(0) };
}
unsafe extern "C" fn source(_: *mut c_void, flags: u32) -> i32 {
    SOURCE.set(flags);
    if flags != 0 && MODE.get() == 3 {
        -42
    } else {
        0
    }
}
unsafe extern "C" fn take(
    _: *mut c_void,
    sink: abi::rptadv_remote_sink_v1,
    context: *mut c_void,
) -> i32 {
    if !READY.get() {
        return 1;
    }
    if MODE.get() == 4 {
        return -42;
    }
    let bytes: &[u8] = if MODE.get() == 5 {
        b"malformed"
    } else if EXPECT_STATUS.get() {
        br#"{"version":1,"kind":"status","requested":null,"applied":{"mode":1},"observed_values":null}"#
    } else {
        br#"{"version":1,"kind":"applied"}"#
    };
    // SAFETY: the host lends a synchronous output collector through this call.
    unsafe { sink.unwrap()(context, bytes.as_ptr(), bytes.len() as u32) };
    0
}
unsafe extern "C" fn destroy(_: *mut c_void) {
    DESTROYED.set(DESTROYED.get() + 1);
}
unsafe extern "C" fn service(_: *mut c_void, _: *mut c_void) -> i32 {
    0
}
unsafe extern "C" fn bind_metadata(
    _: *mut c_void,
    _: *mut c_void,
    _: abi::rptadv_radio_metadata_v1,
) -> i32 {
    0
}
unsafe extern "C" fn submit(
    _: *mut c_void,
    radio: *mut c_void,
    request: *const abi::UrpRemoteOperation,
    flags: u32,
    out: *mut abi::rptadv_remote_ticket_v1,
) -> i32 {
    // SAFETY: the host lends a complete operation and writable ticket result.
    let request = unsafe { &*request };
    if EXPECT_STATUS.get() {
        STATUS_REQUESTS.set(STATUS_REQUESTS.get() + 1);
        let expected = RemoteCommand::Status { long: true }.wire();
        assert_eq!(request.operation, expected.operation);
        assert_eq!(request.selector, expected.selector);
    } else {
        assert_eq!(
            (request.operation, request.selector, request.magnitude),
            (12, 9, 125)
        );
    }
    assert_eq!(flags, EXPECTED_FLAGS.get());
    if MODE.get() == 1 {
        return 1;
    }
    if MODE.get() == 2 {
        return -42;
    }
    // SAFETY: the test functions and radio reservation remain live until destroy.
    unsafe {
        out.write(abi::rptadv_remote_ticket_v1 {
            struct_size: std::mem::size_of::<abi::rptadv_remote_ticket_v1>() as u32,
            abi_version: 1,
            context: radio,
            source: Some(source),
            take: Some(take),
            destroy: Some(destroy),
        })
    };
    0
}

fn remote_table() -> abi::rptadv_host_services_v11 {
    let mut table = service_table();
    table.radio_remote_submit = Some(submit);
    table.radio_metadata_bind = Some(bind_metadata);
    table.radio_service = Some(service);
    table.radio_quiesce = Some(service);
    table.radio_ready = Some(service);
    table
}

pub(super) fn remote_services() -> HostServices {
    unsafe { HostServices::open(Box::leak(Box::new(remote_table()))) }.unwrap()
}

pub(super) fn remote_configuration() -> PreparedConfiguration {
    configuration(
        "usb",
        &[
            (Kind::Radio, "", json!({"startup_memory":1})),
            (
                Kind::Control,
                "",
                json!({"enabled":true,"backend":"hamlib","access":"open","hamlib":{"model":"RIG_MODEL_DUMMY"}}),
            ),
            (
                Kind::Limits,
                "",
                json!({"rx_ranges_mhz":[[144,148]],"tx_ranges_mhz":[[144,148]],"modes":["FM"]}),
            ),
            (
                Kind::Memories,
                "",
                json!({"entries":[{"frequency":146.52,"offset":{"enabled":false,"direction":"plus","frequency":0.6},"mode":"FM","tx_ctcss":{"enabled":false,"frequency":100},"rx_ctcss":{"enabled":false,"frequency":100}}]}),
            ),
        ],
    )
}

fn active_device(host: &Host) -> &str {
    &host
        .runtime
        .modular_configuration()
        .unwrap()
        .radio
        .port(LOCAL.parse().unwrap())
        .unwrap()
        .interface
        .audio
        .device_identifier
}

#[test]
fn link_unkey_delivers_the_buffered_read_only_rig_status_to_its_radio() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    READY.set(false);
    SOURCE.set(0);
    DESTROYED.set(0);
    MODE.set(0);
    EXPECTED_FLAGS.set(0);
    EXPECT_STATUS.set(true);
    STATUS_REQUESTS.set(0);
    let mut host = Host::fixture_start(
        remote_configuration(),
        media(),
        remote_services(),
        Instant::now(),
        clock(),
    )
    .unwrap();
    let state = attach(
        &mut host,
        "2000",
        LinkAction::PermanentTransceive,
        Mode::TRANSCEIVE,
    );
    let node = host.runtime.node(LOCAL).unwrap();
    assert!(
        node.links()
            .manager()
            .snapshot()
            .iter()
            .any(|link| { link.name == "2000" && link.permanent && !link.retrying })
    );
    state.lock().unwrap().input.extend([
        Input::Text(b"!NEWKEY!"),
        Input::RadioKey,
        Input::Digit(b'*'),
        Input::Digit(b'6'),
        Input::Digit(b'5'),
        Input::Digit(b'1'),
    ]);
    pump_until(&mut host, |_| state.lock().unwrap().input.is_empty());
    assert!(host.remote_pending.is_empty());
    state.lock().unwrap().input.push_back(Input::RadioUnkey);
    pump_until(&mut host, |host| host.remote_pending.len() == 1);
    READY.set(true);
    host.pump(clock()).unwrap();
    assert!(host.remote_pending.is_empty());
    assert_eq!(STATUS_REQUESTS.get(), 1);
    READY.set(false);

    // Both the unkey and the remote hangup can arrive between controller polls.
    state.lock().unwrap().input.extend([
        Input::RadioKey,
        Input::Digit(b'*'),
        Input::Digit(b'6'),
        Input::Digit(b'5'),
        Input::Digit(b'1'),
        Input::RadioUnkey,
        Input::Text(b"!!DISCONNECT!!"),
    ]);
    let control = &host.peers[0].control;
    let reply = control.reply_target();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !control.remote_hung_up() || !reply.ended() {
        assert!(Instant::now() < deadline, "remote peer did not hang up");
        std::thread::sleep(Duration::from_millis(1));
    }
    pump_until(&mut host, |host| host.peers.is_empty());
    assert!(host.remote_pending.is_empty());
    assert_eq!(
        STATUS_REQUESTS.get(),
        1,
        "ended peer cannot issue rig commands"
    );
    let node = host.runtime.node(LOCAL).unwrap();
    assert!(
        node.links()
            .manager()
            .snapshot()
            .iter()
            .any(|link| link.name == "2000" && link.permanent && link.retrying && link.paused),
        "remote hangup must leave permanent link intent paused"
    );
    let work = node.work().unwrap();
    assert!(node.links().take_retry(u64::MAX, work).is_none());
    assert!(host.fixture_stop(20));
    assert_eq!(DESTROYED.get(), 1, "one read-only status ticket");
    EXPECT_STATUS.set(false);
}

#[test]
fn host_remote_completion_is_nonblocking_and_reload_revokes_pending_work() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    READY.set(false);
    SOURCE.set(0);
    DESTROYED.set(0);
    MODE.set(0);
    EXPECTED_FLAGS.set(1);
    let services = remote_services();
    let mut host = Host::fixture_start(
        remote_configuration(),
        media(),
        services,
        Instant::now(),
        clock(),
    )
    .unwrap();
    let operation = || {
        let mut operation = DigitOperation::new(
            Command {
                action: LinkAction::RemoteBase,
                node: String::new(),
            },
            None,
        );
        operation.remote = Some(RemoteCommand::SetSetting {
            selector: 9,
            value: DecimalValue {
                negative: false,
                magnitude: 125,
                decimal_places: 0,
            },
        });
        operation
    };
    host.immediate(LOCAL, LinkEffect::RemoteBase(operation()), clock())
        .unwrap();
    assert_eq!(host.remote_pending.len(), 1);
    host.pump(clock()).unwrap();
    assert_eq!(host.remote_pending.len(), 1);
    assert_eq!(SOURCE.get(), 2);
    READY.set(true);
    host.pump(clock()).unwrap();
    assert!(host.remote_pending.is_empty());
    assert_eq!(DESTROYED.get(), 1);
    assert_eq!(SOURCE.get(), 0);
    READY.set(false);
    host.immediate(LOCAL, LinkEffect::RemoteBase(operation()), clock())
        .unwrap();
    host.fixture_reload(remote_configuration(), clock())
        .unwrap();
    host.pump_remote(clock());
    assert!(host.remote_pending.is_empty());
    assert_eq!(DESTROYED.get(), 2);
    assert_eq!(SOURCE.get(), 0);
    // A request with no remote operation fails shared authorization before any
    // physical callback. Synchronous failures never acquire a pending ticket.
    let mut denied = operation();
    denied.remote = None;
    assert_eq!(
        host.submit_remote(LOCAL, denied, clock()),
        Err(RuntimeError::Rejected)
    );
    for mode in [1, 2] {
        MODE.set(mode);
        host.submit_remote(LOCAL, operation(), clock()).unwrap();
        assert!(host.remote_pending.is_empty());
        assert_eq!(DESTROYED.get(), 2);
    }
    READY.set(true);
    for (offset, mode) in [3, 4, 5].into_iter().enumerate() {
        MODE.set(mode);
        host.submit_remote(LOCAL, operation(), clock()).unwrap();
        assert_eq!(host.remote_pending.len(), 1);
        host.pump_remote(clock());
        assert!(host.remote_pending.is_empty());
        assert_eq!(DESTROYED.get(), 3 + offset as u32);
        assert_eq!(SOURCE.get(), 0);
    }
    MODE.set(0);
    READY.set(false);
    EXPECTED_FLAGS.set(0);
    host.runtime.incoming(LOCAL, "2000", true).unwrap();
    let signals = rpt_advanced_core::link::PeerSignals::new();
    let reply = signals.reply_target();
    let links = host.runtime.node(LOCAL).unwrap().links();
    links
        .attach_ingress(PeerIdentity::from_operator("2000").unwrap(), reply.clone())
        .unwrap();
    links.peer_digit("2000", '*', clock().now_ms, reply.clone());
    let mut request = operation();
    request.origin = Some("2000".into());
    request.reply = Some(reply);
    host.submit_remote(LOCAL, request, clock()).unwrap();
    assert_eq!(host.remote_pending.len(), 1);
    signals.end();
    host.pump_remote(clock());
    assert!(host.remote_pending.is_empty());
    assert_eq!(DESTROYED.get(), 6);
    assert_eq!(SOURCE.get(), 0);
    host.runtime.node(LOCAL).unwrap().links().ended("2000");
    host.runtime.peer_detached(LOCAL, "2000", clock().now_ms);
    assert!(host.fixture_stop(1000));
}

#[test]
fn remote_configuration_requires_complete_host_operations_before_device_activation() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert!(
        Host::fixture_start(
            remote_configuration(),
            media(),
            services(),
            Instant::now(),
            clock()
        )
        .is_err()
    );
}

#[test]
fn host_keeps_reload_configuration_until_radio_activation_is_ready() {
    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    thread_local! { static ACTIVATION: Cell<i32> = const { Cell::new(0) }; }
    unsafe extern "C" fn ready(_: *mut c_void, _: *mut c_void) -> i32 {
        let status = ACTIVATION.get();
        if status < 0 {
            ACTIVATION.set(0);
        }
        status
    }
    let mut table = service_table();
    table.radio_ready = Some(ready);
    let services = unsafe { HostServices::open(Box::leak(Box::new(table))) }.unwrap();
    let mut host = Host::fixture_start(
        stations(&[], &[]),
        media(),
        services,
        Instant::now(),
        clock(),
    )
    .unwrap();
    let published_meters = |host: &Host| {
        crate::host::site::with_live_station(&host.leases, LOCAL, |worker, _| worker.meters())
    };
    ACTIVATION.set(1);
    let mut first_port = host
        .fixture_begin_reload(configuration("usb", &[]), clock())
        .unwrap();
    assert!(!first_port.poll(&mut host, clock()).unwrap());
    assert!(host.leases[0].1.lock().unwrap().worker.is_some());
    assert!(published_meters(&host).is_none());
    ACTIVATION.set(0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !first_port.poll(&mut host, clock()).unwrap() {
        assert!(Instant::now() < deadline, "first port did not activate");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(published_meters(&host).is_some());

    let revision = host.runtime.revision();
    ACTIVATION.set(1);
    let mut adoption = host
        .fixture_begin_reload(configuration("replacement", &[]), clock())
        .unwrap();
    assert_eq!(
        host.fixture_begin_reload(configuration("second", &[]), clock())
            .err(),
        Some(RuntimeError::Busy)
    );
    assert_eq!(host.runtime.revision(), revision);
    assert_eq!(active_device(&host), "usb");
    assert!(!adoption.poll(&mut host, clock()).unwrap());
    assert_eq!(host.runtime.revision(), revision);
    ACTIVATION.set(0);
    pump_until(&mut host, |host| adoption.poll(host, clock()).unwrap());
    assert!(host.runtime.revision() > revision);
    assert_eq!(active_device(&host), "replacement");
    assert!(host.fixture_stop(1000));
    let mut host = Host::fixture_start(
        configuration("usb", &[]),
        media(),
        services,
        Instant::now(),
        clock(),
    )
    .unwrap();
    let revision = host.runtime.revision();
    ACTIVATION.set(1);
    let mut adoption = host
        .fixture_begin_reload(configuration("rejected", &[]), clock())
        .unwrap();
    ACTIVATION.set(-123);
    let deadline = Instant::now() + Duration::from_secs(2);
    let result = loop {
        match adoption.poll(&mut host, clock()) {
            Ok(false) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
            terminal => break terminal,
        }
    };
    assert_eq!(result, Err(RuntimeError::Device));
    assert_eq!(host.runtime.revision(), revision);
    assert_eq!(active_device(&host), "usb");
    assert!(
        crate::fixture::SCHEDULER_NOTICES
            .lock()
            .unwrap()
            .iter()
            .any(|notice| notice.contains(&format!("radio {LOCAL} activation failed: -123")))
    );
    // The fixture's readiness callback reports its activation fault once.
    // Retry the same station plan after the incumbent has been restored.
    assert!(published_meters(&host).is_some());
    host.fixture_reload(configuration("rejected", &[]), clock())
        .unwrap();
    assert_eq!(active_device(&host), "rejected");
    assert!(host.runtime.revision() > revision);
    assert!(published_meters(&host).is_some());
    assert_eq!(host.poll_reload(clock()), Ok(true));
    host.stop(1000);
}

#[test]
fn rig_status_waits_for_its_ticket_and_only_the_receiver_hears_the_reply() {
    use crate::{
        lifecycle::{
            SKIP_TICKER_THREAD, rptadv_product_descriptor_v1,
            tests::{fixture_engine, fixture_stop},
        },
        management::status::edges::Payload,
    };
    use rpt_advanced_core::command_language::{MacroOutcome, prepare_runtime_action};
    use std::sync::atomic::Ordering::{Acquire, Release};

    fn on_rig<T: Send + 'static>(
        engine: &Arc<crate::lifecycle::Engine>,
        f: impl FnOnce(&mut Host) -> T + Send + 'static,
    ) -> T {
        engine.run(move |host| Ok(f(host))).unwrap()
    }

    struct StopRig<'a>(&'a std::sync::atomic::AtomicBool, bool);
    impl Drop for StopRig<'_> {
        fn drop(&mut self) {
            let result = fixture_stop();
            self.0.store(self.1, Release);
            EXPECT_STATUS.set(false);
            if !std::thread::panicking() {
                assert_eq!(result, 0);
            }
        }
    }

    let _serial = crate::fixture::LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let output = crate::fixture::watch_output(LOCAL);
    let prior = output
        .measure_without_carrier
        .swap(true, std::sync::atomic::Ordering::AcqRel);
    SKIP_TICKER_THREAD.store(true, Release);
    let table = Box::leak(Box::new(remote_table()));
    let _stop = StopRig(&output.measure_without_carrier, prior);
    // SAFETY: the static control descriptor and retained service table outlive the owner.
    let engine = unsafe {
        fixture_engine(
            remote_configuration(),
            table,
            crate::fixture::control_descriptor(),
        )
    }
    .unwrap();
    let radio_messages = || {
        engine.fixture_schedule_tick().unwrap();
        on_rig(&engine, |host| {
            let (lost, edges) = host.status_edges.drain();
            assert!(!lost);
            edges
                .into_iter()
                .filter_map(|edge| match edge.payload {
                    Payload::Telemetry {
                        value: Some(value), ..
                    } if value["category"] == "message" && value["audience"] == "local" => {
                        Some(value)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
    };
    on_rig(&engine, |_| STATUS_REQUESTS.set(0));
    let before = output.audible.load(Acquire);
    for busy in [false, true] {
        let at = engine.clock();
        let response = on_rig(&engine, move |host| {
            EXPECT_STATUS.set(true);
            EXPECTED_FLAGS.set(0);
            READY.set(false);
            MODE.set(i32::from(busy));
            let action =
                prepare_runtime_action(&json!({"action":"execute_dtmf","digits":"*651#"})).unwrap();
            let (_, effect) = host
                .runtime
                .management_action(LOCAL.parse().unwrap(), "operator", &action, at)
                .unwrap();
            let LinkEffect::CommandQueued(response) = effect else {
                panic!("expected a queued command program");
            };
            response
        });
        engine.fixture_schedule_tick().unwrap();
        assert_eq!(
            on_rig(&engine, |host| host.remote_pending.len()),
            usize::from(!busy)
        );
        if !busy {
            engine.fixture_schedule_tick().unwrap();
            assert_eq!(
                response.outcome(),
                None,
                "provider has not released its status"
            );
            on_rig(&engine, |_| READY.set(true));
        }
        engine.fixture_schedule_tick().unwrap();
        assert_eq!(
            response.outcome(),
            Some(if busy {
                MacroOutcome::Rejected
            } else {
                MacroOutcome::Completed
            })
        );
    }

    // Let the live TX callback inspect anything offered by either management request.
    let quiet = output.dekeyed.load(Acquire);
    let until = Instant::now() + Duration::from_secs(3);
    while output.dekeyed.load(Acquire) < quiet + 3 {
        assert!(Instant::now() < until, "idle transmitter did not advance");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        radio_messages().is_empty(),
        "a management status entered the RF queue"
    );
    assert_eq!(output.audible.load(Acquire), before);

    on_rig(&engine, |_| {
        MODE.set(0);
        READY.set(false);
        EXPECTED_FLAGS.set(1);
    });
    // SAFETY: the linked Product descriptor and the borrowed digits are valid for each call.
    let digit = unsafe { &*rptadv_product_descriptor_v1() }.digit.unwrap();
    for symbol in b"*651#" {
        let mut completed = 0;
        assert_eq!(
            unsafe { digit(LOCAL.as_ptr().cast(), LOCAL.len(), *symbol, &mut completed) },
            0
        );
        assert_eq!(completed, u32::from(*symbol == b'#'));
    }
    on_rig(&engine, |host| {
        assert_eq!(host.remote_pending.len(), 1);
        READY.set(true);
    });
    engine.fixture_schedule_tick().unwrap();
    let until = Instant::now() + Duration::from_secs(6);
    let mut reported = false;
    while !reported || output.audible.load(Acquire) == before {
        assert!(
            Instant::now() < until,
            "receiver did not hear the reported rig status"
        );
        reported |= radio_messages().iter().any(|value| {
            value["phase"] == "playing"
                && value["display_text"]
                    .as_str()
                    .is_some_and(|text| text.contains("Applied settings"))
        });
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(on_rig(&engine, |_| STATUS_REQUESTS.get()), 3);
}

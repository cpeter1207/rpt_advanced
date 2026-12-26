use super::*;
use crate::phone::AccountRow;

pub(crate) fn a_final_call_is_rejected_when_readiness_changes(host: &PhoneHost, call: PrivateCall) {
    let (port, account, _) = call.identity();
    let port = uuid::Uuid::parse_str(port).unwrap();
    let account = uuid::Uuid::parse_str(account).unwrap();
    let mut attempt = host
        .begin_dial(
            *port.as_bytes(),
            *account.as_bytes(),
            call.generations().0,
            "741",
        )
        .unwrap();
    let Some(Request::Dial { result, .. }) = attempt.command.take() else {
        panic!("expected a dial awaiting its worker");
    };
    assert!(result.send(DialReply::Final(Ok(call))).is_ok());
    let mut observed = [2, 1].into_iter();
    assert!(matches!(
        attempt.poll_with_readiness(|| Ok(observed.next().unwrap())),
        Err(Error::Retired)
    ));
    assert_eq!(observed.next(), None);
}

fn account(server: &str, port: u16, jitter_ms: [u32; 3]) -> PreparedAccount {
    PreparedAccount::copy(AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation: 1,
        protocol: Protocol::Sip,
        server,
        port,
        username: "desk",
        credential: b"fixture-only",
        jitter_ms,
    })
    .unwrap()
}

#[test]
fn a_dormant_selection_can_be_reversed_without_registering() {
    use std::{io::ErrorKind, net::UdpSocket};

    let registrar = UdpSocket::bind("127.0.0.1:0").unwrap();
    registrar.set_nonblocking(true).unwrap();
    let address = registrar.local_addr().unwrap();
    let provider = |variable, soname| {
        std::env::var_os(variable).map_or_else(|| PathBuf::from(soname), PathBuf::from)
    };
    let host = PhoneHost::new(
        NativePaths {
            sip: provider("RPTADV_SIP_TEST_PROVIDER", "librptadv_sip_adapter.so.2"),
            jitter: provider(
                "RPTADV_JITTER_TEST_PROVIDER",
                "librptadv_jitter_adapter.so.1",
            ),
            #[cfg(feature = "native-fixtures")]
            iax: PathBuf::new(),
            g711: PathBuf::new(),
        },
        Arc::new(|_| panic!("no incoming call is expected")),
    );
    let row = || account("127.0.0.1", address.port(), [20, 40, 100]);
    assert_eq!(host.prepare(vec![row(), row()]), Err(Error::Input));
    let ticket = host.prepare(vec![row()]).unwrap();
    assert_eq!(host.prepare(Vec::new()), Err(Error::Retired));
    assert_eq!(host.stop(), Ok(false));
    assert_eq!(host.drive(ticket, true), Ok(true));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 1), Err(Error::Retired));
    assert_eq!(host.release(ticket), Ok(()));
    assert_eq!(host.release(ticket), Err(Error::Retired));
    assert_eq!(host.stop_within(Duration::from_secs(2)), Ok(true));
    assert_eq!(host.prepare(Vec::new()), Err(Error::Retired));
    assert_eq!(
        registrar.recv(&mut [0; 512]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn a_retained_registrar_keeps_its_resolved_address_on_jitter_change() {
    let id = String::from("account");
    let rows =
        |server, jitter| BTreeMap::from([(id.clone(), Arc::new(account(server, 5060, jitter)))]);
    let original = rows("localhost", [20, 40, 100]);
    let retained = resolve(&original, &BTreeMap::new()).unwrap();
    let address = retained[&id].remote();
    assert!(address.ip().is_loopback());
    assert_eq!(address.port(), 5060);
    let unchanged = resolve(&original, &retained).unwrap();
    assert!(Arc::ptr_eq(&unchanged[&id], &retained[&id]));
    let changed = rows("localhost", [20, 60, 100]);
    let updated = resolve(&changed, &retained).unwrap();
    assert_eq!(updated[&id].remote(), address);
    assert_eq!(updated[&id].account.jitter_ms(), [20, 60, 100]);
    let different = rows("127.0.0.1", [20, 60, 100]);
    assert!(matches!(resolve(&different, &retained), Err(Error::Input)));
    let unspecified = rows("0.0.0.0", [20, 40, 100]);
    assert!(matches!(
        resolve(&unspecified, &BTreeMap::new()),
        Err(Error::Input)
    ));
}

#[test]
fn pending_selection_needs_both_workers_and_exact_registration_receipts() {
    let row = Arc::new(account("127.0.0.1", 5060, [20, 40, 100]));
    let id = row.account_id().to_string();
    let (result, _receipt) = mpsc::sync_channel(1);
    let now = Instant::now();
    let mut plan = PendingSelection {
        started: now,
        rows: BTreeMap::from([(id.clone(), row)]),
        result,
    };
    let mut observed = BTreeMap::from([(id.clone(), (1, 2))]);
    assert_eq!(
        plan.outcome(&observed, true, Ok(()), Ok(true)),
        Some(Ok(()))
    );
    assert_eq!(plan.outcome(&observed, false, Ok(()), Ok(true)), None);
    assert_eq!(plan.outcome(&observed, true, Ok(()), Ok(false)), None);
    assert_eq!(
        plan.outcome(&observed, false, Err(Error::Provider), Ok(true)),
        Some(Err(Error::Provider))
    );
    assert_eq!(
        plan.outcome(&observed, true, Ok(()), Err(&Error::Provider)),
        Some(Err(Error::Provider))
    );
    assert_eq!(plan.outcome(&BTreeMap::new(), true, Ok(()), Ok(true)), None);
    observed.insert(id.clone(), (2, 2));
    assert_eq!(plan.outcome(&observed, true, Ok(()), Ok(true)), None);
    observed.insert(id, (1, 4));
    assert_eq!(
        plan.outcome(&observed, true, Ok(()), Ok(true)),
        Some(Err(Error::Provider))
    );
    plan.started = now - Duration::from_secs(70);
    assert_eq!(
        plan.outcome(&BTreeMap::new(), true, Ok(()), Ok(true)),
        Some(Err(Error::Provider))
    );
}

#[test]
fn failing_one_transport_discards_its_old_observations_without_hiding_the_other() {
    let mut observed = BTreeMap::new();
    let statuses = [1, 1, 2, 3, 0, 4, 3, 0, 4];
    let native: Vec<_> = statuses
        .iter()
        .enumerate()
        .map(|(state, _)| {
            (
                format!("sip-{state}"),
                crate::sip_provider::Status {
                    generation: state as u64 + 1,
                    state: state as u32,
                    ..Default::default()
                },
            )
        })
        .collect();
    let iax = || vec![(String::from("iax"), 12, 2)];
    record_registrations(&mut observed, iax(), Ok(&native));
    for ((id, native), expected) in native.iter().zip(statuses) {
        assert_eq!(observed[id], (native.generation, expected));
    }
    assert_eq!(observed["iax"], (12, 2));

    record_registrations(&mut observed, iax(), Err(&Error::Provider));
    assert_eq!(observed, BTreeMap::from([(String::from("iax"), (12, 2))]));
}

#[test]
fn a_full_handoff_retries_the_same_request_and_cancels_only_its_owner() {
    let (requests, worker) = mpsc::sync_channel(1);
    let attempt = |destination: &str| {
        let (result, receive) = mpsc::sync_channel(1);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let progress = Arc::new(crate::progress::Progress::default());
        let command = Request::Dial {
            lease: uuid::Uuid::nil(),
            progress: Arc::clone(&progress),
            port: String::from("port"),
            account: String::from("account"),
            generation: 1,
            destination: destination.to_owned(),
            cancel: Arc::clone(&cancel),
            result,
        };
        DialAttempt {
            lease: uuid::Uuid::nil(),
            port: [1; 16],
            account: [2; 16],
            generation: 1,
            requests: requests.clone(),
            command: Some(command),
            result: receive,
            #[cfg(feature = "native-fixtures")]
            iax: None,
            cancel,
            progress,
        }
    };
    let mut first = attempt("111");
    let mut second = attempt("222");
    assert!(first.advance().unwrap().is_none());
    assert!(second.advance().unwrap().is_none());
    let Request::Dial {
        destination,
        cancel,
        result,
        ..
    } = worker.try_recv().unwrap()
    else {
        panic!("first dial missing")
    };
    assert_eq!(destination, "111");
    assert!(!cancel.load(std::sync::atomic::Ordering::Acquire));
    drop(first);
    assert!(cancel.load(std::sync::atomic::Ordering::Acquire));
    assert!(result.send(DialReply::Final(Err(Error::Retired))).is_err());
    assert!(second.advance().unwrap().is_none());
    let Request::Dial {
        destination,
        cancel,
        result,
        ..
    } = worker.try_recv().unwrap()
    else {
        panic!("second dial missing")
    };
    assert_eq!(destination, "222");
    assert!(!cancel.load(std::sync::atomic::Ordering::Acquire));
    assert!(result.send(DialReply::Final(Err(Error::Provider))).is_ok());
    assert!(matches!(second.advance(), Err(Error::Provider)));
    assert!(matches!(worker.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn native_account_worker_start_failure_is_propagated_without_a_call() {
    let jitter = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
        .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
    let paths = NativePaths {
        jitter: jitter.into(),
        sip: PathBuf::new(),
        iax: PathBuf::new(),
        g711: PathBuf::new(),
    };
    REFUSE_WORKER_START.set(true);
    assert!(matches!(
        Worker::open(
            &paths,
            Arc::new(|_| panic!("a refused worker cannot admit a call"))
        ),
        Err(Error::Provider)
    ));
    assert!(!REFUSE_WORKER_START.get());
}

#[test]
fn a_cancelled_dial_remains_retired_when_the_worker_receives_it() {
    let jitter = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
        .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
    let paths = NativePaths {
        jitter: jitter.into(),
        sip: PathBuf::new(),
        #[cfg(feature = "native-fixtures")]
        iax: PathBuf::new(),
        g711: PathBuf::new(),
    };
    let mut worker = Worker::open(
        &paths,
        Arc::new(|_| panic!("an unowned request cannot admit a call")),
    )
    .unwrap();

    for (cancelled, expected) in [(true, Error::Retired), (false, Error::Provider)] {
        let (result, reply) = mpsc::sync_channel(1);
        let request = Request::Dial {
            lease: uuid::Uuid::nil(),
            progress: Arc::new(crate::progress::Progress::default()),
            port: uuid::Uuid::from_bytes([1; 16]).to_string(),
            account: uuid::Uuid::from_bytes([2; 16]).to_string(),
            generation: 1,
            destination: "741".into(),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(cancelled)),
            result,
        };
        assert!(worker.requests.send(request).is_ok());
        assert!(matches!(
            reply.recv_timeout(Duration::from_secs(2)),
            Ok(DialReply::Final(Err(error))) if error == expected
        ));
    }
    assert_eq!(worker.stop(Duration::from_secs(2)), Ok(true));
}

#[test]
fn an_unconfirmed_iax_selection_cannot_accept_a_queued_dial_or_report_clean_shutdown() {
    let jitter = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
        .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
    let paths = NativePaths {
        jitter: jitter.into(),
        sip: PathBuf::new(),
        #[cfg(feature = "native-fixtures")]
        iax: PathBuf::new(),
        g711: PathBuf::new(),
    };
    let mut worker = Worker::open(
        &paths,
        Arc::new(|_| panic!("an unconfirmed account cannot admit a call")),
    )
    .unwrap();
    let row = PreparedAccount::copy(crate::phone::AccountRow {
        port_id: [1; 16],
        account_id: [2; 16],
        generation: 1,
        protocol: Protocol::Iax2,
        server: "127.0.0.1",
        port: 4569,
        username: "test",
        credential: b"fixture-only",
        jitter_ms: [20, 40, 100],
    })
    .unwrap();
    let port = row.port_id().to_string();
    let account = row.account_id().to_string();
    let selection = worker
        .select(BTreeMap::from([(account.clone(), Arc::new(row))]))
        .unwrap()
        .unwrap();
    assert_eq!(
        selection.recv_timeout(Duration::from_secs(2)).unwrap(),
        Err(Error::Provider)
    );

    let (result, reply) = mpsc::sync_channel(1);
    let request = Request::Dial {
        lease: uuid::Uuid::nil(),
        progress: Arc::new(crate::progress::Progress::default()),
        port,
        account,
        generation: 1,
        destination: "741".into(),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        result,
    };
    assert!(worker.requests.send(request).is_ok());
    assert!(matches!(
        reply.recv_timeout(Duration::from_secs(2)),
        Ok(DialReply::Final(Err(Error::Retired)))
    ));
    assert_eq!(worker.stop(Duration::from_secs(2)), Err(Error::Provider));
}

// Keep the control owner live while its existing worker requests and receipts are
// advanced manually. The real registrar tests exercise production worker service.
fn configured_control_owner() -> (PhoneHost, Receiver<Request>) {
    control_owner_for(Arc::new(account("127.0.0.1", 5060, [20, 40, 100])))
}

fn control_owner_for(row: Arc<PreparedAccount>) -> (PhoneHost, Receiver<Request>) {
    let host = PhoneHost::new(
        NativePaths {
            sip: PathBuf::new(),
            #[cfg(feature = "native-fixtures")]
            iax: PathBuf::new(),
            g711: PathBuf::new(),
            jitter: PathBuf::new(),
        },
        Arc::new(|_| panic!("no incoming call is expected")),
    );
    let key = row.account_id().to_string();
    let generation = row.generation();
    let (requests, pending) = mpsc::sync_channel(1);
    let (_, departed) = mpsc::sync_channel(1);
    {
        let mut state = host.state.lock().unwrap();
        state.selected.insert(key.clone(), row);
        state.worker = Some(Worker {
            requests,
            #[cfg(feature = "native-fixtures")]
            providers: Providers::default(),
            finished: None,
            departed,
            stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            retired_uncertain: false,
            #[cfg(feature = "native-fixtures")]
            live_jitter: false,
            observed: Arc::new(Mutex::new(BTreeMap::from([(key, (generation, 2))]))),
        });
    }
    (host, pending)
}

// Deliver the exact public dial request to a deterministic selected-account mailbox.
pub(crate) fn forward_iax_dial(
    row: Arc<PreparedAccount>,
    forward: impl FnOnce(
        String,
        Arc<std::sync::atomic::AtomicBool>,
        SyncSender<DialReply>,
    ) -> crate::iax::DialHandoff,
) -> (PhoneHost, DialAttempt) {
    let (host, requests) = control_owner_for(Arc::clone(&row));
    let mut attempt = host
        .begin_dial(
            *row.port_id().as_bytes(),
            *row.account_id().as_bytes(),
            row.generation(),
            "1842",
        )
        .unwrap();
    assert!(attempt.poll(&host).unwrap().is_none());
    let Request::Dial {
        destination,
        cancel,
        result,
        ..
    } = requests.try_recv().unwrap()
    else {
        panic!("expected the selected account's dial request");
    };
    let handoff = forward(destination, cancel, result.clone());
    assert!(result.try_send(DialReply::Iax(handoff)).is_ok());
    assert!(attempt.poll(&host).unwrap().is_none());
    (host, attempt)
}

pub(crate) fn configured_account_status(status: u32) -> PhoneHost {
    let (host, _) = configured_control_owner();
    {
        let state = host.state.lock().unwrap();
        let mut observed = state.worker.as_ref().unwrap().observed.lock().unwrap();
        observed.values_mut().next().unwrap().1 = status;
    }
    host
}

#[test]
fn a_provider_without_live_jitter_retains_the_running_selection() {
    let (host, requests) = configured_control_owner();
    let changed = account("127.0.0.1", 5060, [20, 60, 100]);
    assert_eq!(host.prepare(vec![changed]), Err(Error::Provider));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 1), Ok(2));
    assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
    let state = host.state.lock().unwrap();
    assert!(state.ticket.is_none());
    assert_eq!(
        state.selected.values().next().unwrap().jitter_ms(),
        [20, 40, 100]
    );
}

#[test]
fn a_pending_dial_cannot_enter_the_worker_after_registration_readiness_changes() {
    let (host, requests) = configured_control_owner();
    let mut dial = host.begin_dial([1; 16], [2; 16], 1, "222").unwrap();
    {
        let state = host.state.lock().unwrap();
        let mut observed = state.worker.as_ref().unwrap().observed.lock().unwrap();
        observed.values_mut().next().unwrap().1 = 1;
    }
    assert!(matches!(dial.poll(&host), Err(Error::Retired)));
    assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn an_unconfirmed_worker_shutdown_retains_its_failure_after_join() {
    let (host, _requests) = configured_control_owner();
    let mut state = host.state.lock().unwrap();
    let owner = state.worker.as_mut().unwrap();
    let (finish, release) = mpsc::channel();
    let (departure, departed) = mpsc::channel();
    owner.departed = departed;
    owner.finished = Some(thread::spawn(move || {
        let _departure = departure;
        release.recv().map_err(|_| Error::Provider)?;
        Err(Error::Provider)
    }));
    assert_eq!(owner.stop(Duration::ZERO), Ok(false));
    assert_eq!(owner.stop(Duration::from_millis(1)), Ok(false));
    finish.send(()).unwrap();
    assert_eq!(owner.stop(Duration::from_secs(2)), Err(Error::Provider));
    assert!(owner.finished.is_none());
    assert_eq!(owner.stop(Duration::ZERO), Err(Error::Provider));
}

#[test]
fn a_legacy_iax_executor_rejects_unsupported_buffer_policies_before_publication() {
    use std::path::Path;

    let (host, requests) = configured_control_owner();
    let mut client = crate::iax::IaxClient::open(
        Path::new("librptadviax2.so.2"),
        Path::new("librptadv_codec_g711.so.1"),
    )
    .unwrap();
    client.use_legacy_executor_for_test();
    let row = |jitter_ms| crate::calls::echo_account_generation(4569, 1, jitter_ms);
    let initial = Arc::new(row([20, 40, 100]));
    let alternative = row([10, 20, 40]);
    let id = initial.account_id().to_string();
    {
        let mut state = host.state.lock().unwrap();
        state.selected.clear();
        let owner = state.worker.as_mut().unwrap();
        owner.live_jitter = true;
        owner.providers.iax = Some(client);
        *owner.observed.lock().unwrap() = BTreeMap::from([(id.clone(), (1, 2))]);
    }
    // First installation rejects a buffer profile the older executor cannot create.
    assert_eq!(host.prepare(vec![alternative]), Err(Error::Provider));
    {
        host.state
            .lock()
            .unwrap()
            .selected
            .insert(id, Arc::clone(&initial));
    }
    // An installed account also cannot apply an unsupported live policy change.
    assert_eq!(host.prepare(vec![row([10, 20, 40])]), Err(Error::Provider));
    let accepted = host.prepare(vec![row([20, 40, 100])]).unwrap();
    assert_eq!(host.release(accepted), Ok(()));
    assert_eq!(
        host.observe(
            initial.port_id().as_bytes(),
            initial.account_id().as_bytes(),
            1
        ),
        Ok(2)
    );
    assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn pending_configuration_withdrawal_survives_pressure_and_keeps_its_owner_on_failure() {
    let (host, requests) = configured_control_owner();
    assert_eq!(host.stop(), Ok(false));
    let mut dial = host.begin_dial([1; 16], [2; 16], 1, "222").unwrap();
    assert!(dial.poll(&host).unwrap().is_none());
    let withdraw = host.prepare(Vec::new()).unwrap();
    assert_eq!(host.drive(withdraw, false), Ok(false));
    let Request::Dial {
        destination,
        result,
        ..
    } = requests.try_recv().unwrap()
    else {
        panic!("the queued dial must stay first")
    };
    assert_eq!(destination, "222");
    drop(result);
    assert!(matches!(dial.poll(&host), Err(Error::Provider)));
    assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));

    assert_eq!(host.drive(withdraw, false), Ok(false));
    let Request::Select { rows, result, .. } = requests.try_recv().unwrap() else {
        panic!("expected withdrawal after mailbox capacity returns")
    };
    assert!(rows.is_empty());
    assert_eq!(host.drive(withdraw, true), Ok(false));
    assert_eq!(host.release(withdraw), Err(Error::Provider));
    assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
    {
        let mut state = host.state.lock().unwrap();
        let Phase::Applying(waiting) = &mut state.ticket.as_mut().unwrap().phase else {
            panic!("the withdrawal must still be in flight");
        };
        waiting.submitted = Instant::now() - Duration::from_secs(75);
    }
    assert_eq!(host.drive(withdraw, true), Err(Error::Provider));
    assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 1), Ok(2));

    drop(result);
    assert_eq!(host.drive(withdraw, true), Ok(false));
    let Request::Select { rows, result, .. } = requests.try_recv().unwrap() else {
        panic!("expected reversal to restore the prior selection")
    };
    let id = uuid::Uuid::from_bytes([2; 16]).to_string();
    assert_eq!(rows.len(), 1);
    assert!(Arc::ptr_eq(
        &rows[&id],
        &host.state.lock().unwrap().selected[&id]
    ));
    result.send(Err(Error::Provider)).unwrap();
    assert_eq!(host.drive(withdraw, true), Err(Error::Provider));
    assert_eq!(host.release(withdraw), Err(Error::Provider));
    assert_eq!(host.stop(), Ok(false));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 1), Ok(2));
    assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn disconnected_configuration_owner_leaves_an_unsubmitted_plan_reversible() {
    let (host, requests) = configured_control_owner();
    let withdraw = host.prepare(Vec::new()).unwrap();
    let mut dial = host.begin_dial([1; 16], [2; 16], 1, "222").unwrap();
    drop(requests);
    assert!(matches!(dial.poll(&host), Err(Error::Provider)));
    assert_eq!(host.drive(withdraw, false), Err(Error::Provider));
    assert_eq!(host.drive(withdraw, true), Ok(true));
    assert_eq!(host.drive(withdraw, false), Err(Error::Provider));
    assert_eq!(host.release(withdraw), Ok(()));
    assert_eq!(host.observe(&[1; 16], &[2; 16], 1), Ok(2));
    assert_eq!(host.stop(), Ok(false));
}

#[test]
fn installed_paths_scope_only_jitter_to_the_adapter_directory() {
    let directory = Path::new("/opt/station/adapters");
    let paths = NativePaths::installed(directory);
    assert_eq!(
        paths.jitter,
        directory.join(rptadv_jitter_client::JITTER_LIBRARY_NAME)
    );
    assert_eq!(paths.sip, Path::new("librptadv_sip_adapter.so.2"));
    assert_eq!(paths.iax, Path::new("librptadviax2.so.2"));
    assert_eq!(paths.g711, Path::new("librptadv_codec_g711.so.1"));
}

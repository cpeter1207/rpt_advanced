//! Exact controller-owned phone leases and backpressure, with no provider I/O.
use super::*;
use crate::phone::AccountRow;
use std::sync::mpsc::{TryRecvError, sync_channel};

fn row(generation: u64) -> Arc<PreparedAccount> {
    account_row(1, generation)
}

fn account_row(seed: u8, generation: u64) -> Arc<PreparedAccount> {
    Arc::new(
        PreparedAccount::copy(AccountRow {
            port_id: [seed; 16],
            account_id: [seed + 16; 16],
            generation,
            protocol: Protocol::Sip,
            server: "127.0.0.1",
            port: 5060,
            username: "fixture",
            credential: b"fixture-only",
            jitter_ms: [20, 40, 100],
        })
        .unwrap(),
    )
}

#[test]
fn phone_dispatch_publishes_only_the_confirmed_worker_generation_and_lease() {
    let root = Endpoint::systemd();
    let live = row(1);
    let account = live.account_id().to_string();
    let lease = Uuid::from_u128(3);
    let confirmed = Rows::from([(account.clone(), Arc::clone(&live))]);
    let observed = Observed::default();
    let worker = Observed::default();
    let (commands, _mailbox) = sync_channel(1);
    let mut slots = Slots::new();
    slots.insert(
        account.clone(),
        Slot {
            row: Some(Some(Arc::clone(&live))),
            endpoint: Endpoint {
                lease: Arc::new(Mutex::new(lease)),
                ..root.clone()
            },
            observed: Arc::clone(&worker),
            commands,
            stop: Arc::default(),
            task: None,
        },
    );

    for (receipt, published) in [(None, false), (Some((2, 2)), false), (Some((1, 2)), true)] {
        let mut table = worker.lock().unwrap();
        table.clear();
        if let Some(receipt) = receipt {
            table.insert(account.clone(), receipt);
        }
        drop(table);
        publish(&root, &observed, &confirmed, None, &slots).unwrap();
        assert_eq!(
            observed.lock().unwrap().get(&account).copied(),
            published.then_some((1, 2))
        );
        assert_eq!(
            root.leases.lock().unwrap().get(&account).copied(),
            published.then_some(lease)
        );
    }

    let desired = Rows::from([(account.clone(), row(2))]);
    publish(&root, &observed, &confirmed, Some(&desired), &slots).unwrap();
    assert!(observed.lock().unwrap().is_empty());
    assert!(root.leases.lock().unwrap().is_empty());

    *slots[&account].endpoint.lease.lock().unwrap() = Uuid::nil();
    publish(&root, &observed, &confirmed, None, &slots).unwrap();
    assert!(observed.lock().unwrap().is_empty());
    assert!(root.leases.lock().unwrap().is_empty());
}

#[test]
fn phone_dispatch_retries_the_original_grant_and_retires_noncurrent_authority() {
    let live = row(7);
    let port = live.port_id().to_string();
    let account = live.account_id().to_string();
    let lease = Uuid::from_u128(3);
    let (commands, mailbox) = sync_channel(1);
    let mut slots = Slots::new();
    slots.insert(
        account.clone(),
        Slot {
            row: Some(Some(Arc::clone(&live))),
            endpoint: Endpoint {
                lease: Arc::new(Mutex::new(lease)),
                ..Endpoint::systemd()
            },
            observed: Observed::default(),
            commands,
            stop: Arc::default(),
            task: None,
        },
    );
    let root = Endpoint::systemd();
    let observed = Observed::default();
    let mut confirmed = Rows::new();
    let mut route = |slots: &mut Slots, request| {
        dispatch(&root, &observed, &mut confirmed, slots, request).unwrap()
    };
    let progress = Arc::new(Progress::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let dial = |port: &str, generation, lease, result| Request::Dial {
        lease,
        port: port.into(),
        account: account.clone(),
        generation,
        destination: "742".into(),
        progress: Arc::clone(&progress),
        cancel: Arc::clone(&cancel),
        result,
    };
    let (first, _first_reply) = sync_channel(1);
    assert!(route(&mut slots, dial(&port, 7, lease, first)).is_none());
    let (result, replies) = sync_channel(1);
    let pending = route(&mut slots, dial(&port, 7, lease, result)).expect("mailbox backpressure");
    assert!(matches!(replies.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(mailbox.try_recv(), Ok(Request::Dial { .. })));
    assert!(route(&mut slots, pending).is_none());
    let Ok(Request::Dial {
        lease: forwarded_lease,
        generation,
        port: forwarded_port,
        account: forwarded_account,
        destination,
        progress: forwarded_progress,
        cancel: forwarded_cancel,
        result,
    }) = mailbox.try_recv()
    else {
        panic!("original dial must be forwarded after capacity returns");
    };
    assert_eq!((forwarded_lease, generation), (lease, 7));
    assert_eq!(
        (forwarded_port, forwarded_account, destination),
        (port.clone(), account.clone(), "742".to_owned())
    );
    assert!(Arc::ptr_eq(&forwarded_progress, &progress));
    assert!(Arc::ptr_eq(&forwarded_cancel, &cancel));
    assert!(result.send(DialReply::Final(Err(Error::Retired))).is_ok());
    assert!(matches!(
        replies.try_recv(),
        Ok(DialReply::Final(Err(Error::Retired)))
    ));

    for (port, generation, lease) in [
        (port.as_str(), 6, lease),
        ("other", 7, lease),
        (port.as_str(), 7, Uuid::from_u128(4)),
    ] {
        let (result, rejected) = sync_channel(1);
        assert!(route(&mut slots, dial(port, generation, lease, result)).is_none());
        assert_retired(&rejected);
        assert!(matches!(mailbox.try_recv(), Err(TryRecvError::Empty)));
    }

    *slots[&account].endpoint.lease.lock().unwrap() = Uuid::nil();
    let (result, rejected) = sync_channel(1);
    assert!(route(&mut slots, dial(&port, 7, Uuid::nil(), result)).is_none());
    assert_retired(&rejected);
    assert!(matches!(mailbox.try_recv(), Err(TryRecvError::Empty)));

    *slots[&account].endpoint.lease.lock().unwrap() = lease;
    drop(mailbox);
    let (result, rejected) = sync_channel(1);
    assert!(route(&mut slots, dial(&port, 7, lease, result)).is_none());
    assert_retired(&rejected);
}

fn assert_retired(reply: &Receiver<DialReply>) {
    assert!(matches!(
        reply.try_recv(),
        Ok(DialReply::Final(Err(Error::Retired)))
    ));
}

fn selectable(row: &Arc<PreparedAccount>) -> (String, Slot, Receiver<Request>) {
    let account = row.account_id().to_string();
    let (commands, mailbox) = sync_channel(1);
    let slot = Slot {
        row: Some(Some(Arc::clone(row))),
        endpoint: Endpoint {
            lease: Arc::new(Mutex::new(Uuid::from_u128(3))),
            ..Endpoint::systemd()
        },
        observed: Arc::new(Mutex::new(BTreeMap::from([(
            account.clone(),
            (row.generation(), 2),
        )]))),
        commands,
        stop: Arc::default(),
        task: None,
    };
    (account, slot, mailbox)
}

fn next_selection(mailbox: Receiver<Request>) -> (Rows, SyncSender<Result<(), Error>>) {
    let request = mailbox.recv_timeout(Duration::from_secs(2)).unwrap();
    let Request::Select { rows, result, .. } = request else {
        panic!("expected one selected account update");
    };
    (rows, result)
}

#[test]
fn phone_dispatch_selection_reuses_unchanged_rows_and_withdraws_only_removed_accounts() {
    let root = Endpoint::systemd();
    let stable = account_row(1, 1);
    let old = account_row(2, 1);
    let replacement = account_row(2, 2);
    let removed = account_row(3, 1);
    let (stable_id, stable_slot, stable_rx) = selectable(&stable);
    let (replace_id, replace_slot, replace_rx) = selectable(&old);
    let (remove_id, remove_slot, remove_rx) = selectable(&removed);
    let mut slots = Slots::from([
        (stable_id.clone(), stable_slot),
        (replace_id.clone(), replace_slot),
        (remove_id.clone(), remove_slot),
    ]);
    let before = Rows::from([
        (stable_id.clone(), Arc::clone(&stable)),
        (replace_id.clone(), old),
        (remove_id.clone(), removed),
    ]);
    let desired = Rows::from([
        (stable_id.clone(), Arc::clone(&stable)),
        (replace_id.clone(), Arc::clone(&replacement)),
    ]);
    let observed = Observed::default();
    let mut confirmed = before.clone();
    thread::scope(|scope| {
        scope.spawn(|| {
            let (rows, result) = next_selection(replace_rx);
            assert_eq!(rows.len(), 1);
            assert!(Arc::ptr_eq(&rows[&replace_id], &replacement));
            assert!(result.send(Ok(())).is_ok());
        });
        scope.spawn(|| {
            let (rows, result) = next_selection(remove_rx);
            assert!(
                rows.is_empty(),
                "withdraw rather than replace the removed account"
            );
            assert!(result.send(Ok(())).is_ok());
        });
        let (result, reply) = sync_channel(1);
        assert!(
            dispatch(
                &root,
                &observed,
                &mut confirmed,
                &mut slots,
                Request::Select {
                    rows: desired,
                    #[cfg(feature = "native-fixtures")]
                    providers: Providers::default(),
                    result,
                },
            )
            .unwrap()
            .is_none()
        );
        assert!(matches!(reply.try_recv(), Ok(Ok(()))));
    });
    assert!(matches!(stable_rx.try_recv(), Err(TryRecvError::Empty)));
    assert!(slots[&stable_id].selects(Some(&stable)));
    assert!(slots[&replace_id].selects(Some(&replacement)));
    assert!(!slots.contains_key(&remove_id));

    // Until fresh worker receipts arrive, the old confirmed view must expose
    // neither the replaced owner nor the subsequently removed owner.
    publish(&root, &observed, &before, None, &slots).unwrap();
    assert_eq!(
        *observed.lock().unwrap(),
        BTreeMap::from([(stable_id.clone(), (1, 2))])
    );
    assert_eq!(
        *root.leases.lock().unwrap(),
        BTreeMap::from([(stable_id, Uuid::from_u128(3))])
    );
}

#[test]
fn phone_dispatch_selection_hides_a_failed_inflight_owner_but_keeps_undispatched_previous_owner() {
    let root = Endpoint::systemd();
    let rejected = account_row(1, 1);
    let busy = account_row(2, 1);
    let (rejected_id, rejected_slot, rejected_rx) = selectable(&rejected);
    let (busy_id, busy_slot, busy_rx) = selectable(&busy);
    let prior = Rows::from([
        (rejected_id.clone(), Arc::clone(&rejected)),
        (busy_id.clone(), Arc::clone(&busy)),
    ]);
    let desired = Rows::from([
        (rejected_id.clone(), account_row(1, 2)),
        (busy_id.clone(), account_row(2, 2)),
    ]);
    // Fill the second capacity-one lane before apply. Do not drop the receiver:
    // it must prove that its old request remains rather than being overwritten.
    let (result, previous) = sync_channel(1);
    assert!(
        busy_slot
            .commands
            .try_send(Request::Select {
                rows: Rows::from([(busy_id.clone(), Arc::clone(&busy))]),
                #[cfg(feature = "native-fixtures")]
                providers: Providers::default(),
                result,
            })
            .is_ok()
    );
    let mut slots = Slots::from([
        (rejected_id.clone(), rejected_slot),
        (busy_id.clone(), busy_slot),
    ]);
    let observed = Observed::default();
    let mut confirmed = prior.clone();
    let (result, reply) = sync_channel(1);
    thread::scope(|scope| {
        scope.spawn(|| {
            let (rows, result) = next_selection(rejected_rx);
            assert_eq!(rows[&rejected_id].generation(), 2);
            assert!(result.send(Err(Error::Provider)).is_ok());
        });
        assert!(
            dispatch(
                &root,
                &observed,
                &mut confirmed,
                &mut slots,
                Request::Select {
                    rows: desired,
                    #[cfg(feature = "native-fixtures")]
                    providers: Providers::default(),
                    result,
                },
            )
            .unwrap()
            .is_none()
        );
    });
    assert!(matches!(reply.try_recv(), Ok(Err(Error::Provider))));
    for (id, row) in &prior {
        assert!(Arc::ptr_eq(&confirmed[id], row));
    }
    assert_eq!(confirmed.len(), prior.len());
    assert!(slots[&rejected_id].row.is_none());
    assert!(slots[&busy_id].selects(Some(&busy)));
    let Request::Select { rows, result, .. } = busy_rx.try_recv().ok().unwrap() else {
        panic!("full mailbox must keep its original request");
    };
    assert!(Arc::ptr_eq(&rows[&busy_id], &busy));
    assert!(result.send(Ok(())).is_ok());
    assert!(matches!(previous.try_recv(), Ok(Ok(()))));
    assert_eq!(
        *observed.lock().unwrap(),
        BTreeMap::from([(busy_id.clone(), (1, 2))])
    );
    assert_eq!(
        *root.leases.lock().unwrap(),
        BTreeMap::from([(busy_id, Uuid::from_u128(3))])
    );
}

#[test]
fn an_empty_account_slot_needs_no_second_withdrawal() {
    let mut slot = Slot::open(&Endpoint::systemd()).unwrap();
    assert!(slot.selects(None));
    assert!(!slot.selects(Some(&row(1))));
    // An unconfirmed transfer must never be treated as an empty account.
    slot.row = None;
    assert!(!slot.selects(None));
}

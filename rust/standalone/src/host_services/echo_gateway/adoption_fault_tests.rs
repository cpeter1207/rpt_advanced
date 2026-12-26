//! Exercise the bounded mailbox paths without starting a worker process.
use super::super::adoption_tests::key;
use super::*;

fn frontend() -> (Frontend, mpsc::Receiver<Dial>) {
    let (dial, requests) = mpsc::sync_channel(1);
    (
        Frontend {
            state: Mutex::new(State {
                owner: None,
                basis: 0,
                last: 0,
                slot: None,
            }),
            visible: Visible::default(),
            tx: mpsc::sync_channel(1).0,
            dial,
            closing: Arc::default(),
        },
        requests,
    )
}

#[test]
fn outbound_dial_requires_the_selected_remote_answer() {
    use std::cell::Cell;

    for action in ["answer", "cancel", "revoke", "shutdown"] {
        super::super::with_attached_lease(None, |peer, lease| {
            let (f, rx) = frontend();
            let local = lease.key.port.to_string();
            let status = echo::AccountObservation {
                generation: peer.generation,
                registered: 1,
                fresh: 1,
                ..Default::default()
            };
            let worker = uuid::Uuid::new_v4();
            let remote = peer.identity.node;
            f.visible
                .lock()
                .unwrap()
                .insert(lease.key.port, (lease.key, status, worker));
            assert!(!peer.selected(|| true));
            let offer = Cell::new(Some(peer));
            let pending = Cell::new(false);
            let result = f.dial(&local, remote, || {
                if let Some(peer) = offer.take() {
                    let request = rx.try_recv().unwrap();
                    assert_eq!(request.worker, worker);
                    assert_eq!(request.remote, remote);
                    assert!(request.reply.send(peer).is_ok());
                } else if !pending.replace(true) {
                    let mut other = lease.id;
                    other.sequence += 1;
                    assert!(lease.connection(Some(other)).is_err());
                } else {
                    match action {
                        "answer" => lease.connection(Some(lease.id)).unwrap(),
                        "cancel" => return false,
                        "revoke" => lease.revoke(),
                        _ => f.closing.store(true, Ordering::Release),
                    }
                }
                true
            });
            assert!(pending.get());
            if action == "answer" {
                let peer = result.unwrap();
                assert_eq!(peer.state(), 1);
                assert!(peer.selected(|| true));
                assert!(!peer.selected(|| false));
                lease.connection(None).unwrap();
                assert!(!peer.selected(|| true));
            } else {
                assert!(result.is_none());
            }
            assert!(lease.revoked());
        });
    }
}

#[test]
fn invalid_offline_cancelled_and_timed_out_dials_never_publish_a_peer() {
    let (f, rx) = frontend();
    let k = key();
    let local = k.port.to_string();
    for (remote, registered, fresh) in [(0, 1, 1), (42, 0, 1), (42, 1, 0), (42, 1, 1)] {
        let obs = echo::AccountObservation {
            generation: 1,
            registered,
            fresh,
            ..Default::default()
        };
        f.visible
            .lock()
            .unwrap()
            .insert(k.port, (k, obs, uuid::Uuid::new_v4()));
        if remote == 0 || registered == 0 || fresh == 0 {
            assert!(f.dial(&local, remote, || true).is_none());
            assert!(rx.try_recv().is_err());
        }
    }
    assert!(f.dial(&local, 42, || false).is_none());
    assert!(rx.try_recv().unwrap().cancelled.load(Ordering::Acquire));
    assert!(
        f.dial_until(&local, 42, || true, std::time::Instant::now())
            .is_none()
    );
    assert!(rx.try_recv().unwrap().cancelled.load(Ordering::Acquire));
    assert!(
        f.dial(&local, 42, || {
            drop(rx.try_recv().unwrap());
            true
        })
        .is_none()
    );
    f.closing.store(true, Ordering::Release);
    assert!(f.dial(&local, 42, || true).is_none());
    assert!(rx.try_recv().unwrap().cancelled.load(Ordering::Acquire));
}

#[test]
fn a_broken_control_thread_cannot_acknowledge_activation_or_shutdown() {
    let mut owner = HostServicesOwner::new(None).unwrap();
    owner.context.echo_gateway = Some(frontend().0);
    let f = owner.context.echo_gateway.as_ref().unwrap();
    let c = owner.descriptor().context;
    let k = key();
    f.visible
        .lock()
        .unwrap()
        .insert(k.port, (k, Default::default(), uuid::Uuid::new_v4()));
    unsafe {
        let mut out: abi::rptadv_managed_echo_status_v1 = std::mem::zeroed();
        out.struct_size = size_of_val(&out) as u32;
        out.abi_version = 1;
        assert_eq!(
            observe(
                c,
                k.port.as_bytes().as_ptr(),
                [0; 16].as_ptr(),
                k.label,
                &mut out
            ),
            -1
        );
        assert_eq!(begin(c, 0, 1), 0);
        f.closing.store(true, Ordering::Release);
        assert_eq!(row(c, 1, ptr::null()), -1);
        assert_eq!(step(c, 1, 1), -1);
        f.closing.store(false, Ordering::Release);
        {
            let mut s = f.state.lock().unwrap();
            s.slot.as_mut().unwrap().pending = Some((1, mpsc::sync_channel(1).1));
        }
        assert_eq!(step(c, 1, 1), -1);
        f.state.lock().unwrap().slot.as_mut().unwrap().pending = None;
        assert_eq!(step(c, 1, 1), -1);
        f.state.lock().unwrap().owner = Some(std::thread::spawn(|| {
            panic!("synthetic control thread failure")
        }));
        while !f
            .state
            .lock()
            .unwrap()
            .owner
            .as_ref()
            .unwrap()
            .is_finished()
        {
            std::thread::yield_now();
        }
        assert_eq!(shutdown(c), -1);
    }
}

#[test]
fn waiting_for_an_outbound_answer_can_be_cancelled_after_a_mailbox_timeout() {
    use std::cell::{Cell, RefCell};
    let (f, rx) = frontend();
    let k = key();
    let local = k.port.to_string();
    let worker = uuid::Uuid::new_v4();
    f.visible.lock().unwrap().insert(
        k.port,
        (
            k,
            echo::AccountObservation {
                generation: 1,
                registered: 1,
                fresh: 1,
                ..Default::default()
            },
            worker,
        ),
    );
    let retained = RefCell::new(None);
    let checks = Cell::new(0);
    let result = f.dial_until(
        &local,
        42,
        || {
            checks.set(checks.get() + 1);
            if let Ok(request) = rx.try_recv() {
                assert!(request.key == k);
                assert_eq!(request.remote, 42);
                assert_eq!(request.worker, worker);
                *retained.borrow_mut() = Some(request);
            }
            // Keep the reply sender alive across a complete mailbox wait,
            // then withdraw the actual Product interest in the pending call.
            checks.get() < 2
        },
        std::time::Instant::now() + std::time::Duration::from_secs(1),
    );
    assert!(result.is_none());
    assert_eq!(checks.get(), 2);
    let request = retained.into_inner().unwrap();
    assert!(request.cancelled.load(Ordering::Acquire));
}

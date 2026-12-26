use super::super::{
    super::fresh, super::tests::browser_fixture, Control, attachments::tests::with_station,
};
use super::*;
use crate::fixture::station::LOCAL;
use rptadv_station_ipc::service_uid;
use serde_json::json;
use tokio::net::UnixListener;

#[test]
fn a_lost_worker_cannot_replay_an_offer_or_lose_the_station() {
    with_station(|station| async move {
        let start = station.modular_observed();
        let boot = fresh().unwrap();
        let api = Arc::new(Api::with_webrtc("/api/v1", true).unwrap());
        let path = std::env::temp_dir().join(format!("gateway-{boot}.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let key = json!({"port":LOCAL,"session":fresh().unwrap().uuid(),"ice_generation":1});
        let peer = tokio::spawn(async move {
            for fail in [true, false] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ch = Control::negotiate(stream, service_uid()).await.unwrap();
                let start = ch.receive().await.unwrap();
                assert_eq!(start["station"], boot.to_string());
                ch.send(&json!({"worker":fresh().unwrap().uuid(),"bind":"127.0.0.1","turn":null}))
                    .await
                    .unwrap();
                loop {
                    let message = ch.receive().await.unwrap();
                    if message.get("offer").is_some() {
                        if fail {
                            break;
                        }
                        ch.send(&json!({"session":{"key":key,"binding":fresh().unwrap().uuid(),"phase":"pending","answer":null}})).await.unwrap();
                    } else if message.get("routes").is_some() {
                        ch.send(&json!({"routes":[]})).await.unwrap();
                    } else if message.get("refresh").is_some() {
                        ch.send(&json!({"ok":true})).await.unwrap();
                    } else {
                        assert_eq!(message, json!({"stop":{}}));
                        ch.send(&json!({"ok":true})).await.unwrap();
                        break;
                    }
                }
            }
        });
        let setup = Setup {
            station: Arc::downgrade(&station),
            bind: "127.0.0.1".parse().unwrap(),
            turn: None,
        };
        let socket = Socket {
            path: path.clone(),
            uid: service_uid(),
            pid: std::process::id() as i32,
        };
        let gateway = Gateway::on(setup, boot, api, None, socket).unwrap();
        let responses = tokio::task::spawn_blocking(move || {
            let mut browser = browser_fixture();
            let path = format!("/api/v1/webrtc/ports/{LOCAL}/sessions/");
            let mut call = |method, body, who, path: &str, present| {
                let ((), status) = browser.response(who, method, path, body, |req| {
                    assert!(gateway.enqueue(req, present).is_none());
                });
                status
            };
            let alice = Some(("alice", "alice"));
            let offer = Some(r#"{"direction":"receive_only","offer":"v=0"}"#);
            assert_eq!(call("GET", None, None, &path, true), 403);
            assert_eq!(call("GET", None, alice, &path, false), 404);
            assert_eq!(call("GET", None, alice, &format!("{path}?x=1"), true), 400);
            for generation in [boot, fresh().unwrap()] {
                let target = format!("{path}{generation}/{}/", fresh().unwrap());
                assert_eq!(call("GET", None, alice, &target, true), 410);
            }
            assert_eq!(call("GET", None, alice, "/api/v1/unknown/", true), 404);
            assert_eq!(call("GET", None, alice, &path, true), 200);
            assert_eq!(call("POST", offer, alice, &path, true), 503);
            assert_eq!(call("GET", None, alice, &path, true), 200);
            assert_eq!(call("POST", offer, alice, &path, true), 503);
            std::thread::sleep(Duration::from_millis(1100));
            assert_eq!(call("POST", offer, alice, &path, true), 201);
            drop(gateway);
        });
        timeout(Duration::from_secs(15), responses)
            .await
            .unwrap()
            .unwrap();
        timeout(Duration::from_secs(2), peer)
            .await
            .unwrap()
            .unwrap();
        std::fs::remove_file(path).unwrap();
        let end = station.modular_observed();
        assert!(end.status_ready);
        assert_eq!(end.owners, start.owners);
        assert_eq!(end.active_revision, start.active_revision);
    });
}

#[tokio::test]
async fn unread_route_reset_must_end_before_the_first_response_byte() {
    for (mutate, partial, keep) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let live = Observed::default();
        let station = fresh().unwrap().uuid();
        let worker = fresh().unwrap().uuid();
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        let peer = tokio::spawn(async move {
            let mut channel = Control::negotiate(server, service_uid()).await.unwrap();
            channel.receive().await.unwrap();
            channel
                .send(&json!({"worker":worker,"bind":"127.0.0.1","turn":null}))
                .await
                .unwrap();
            // Wait for both writes, leaving the remainder unread at exit.
            for _ in 0..5 {
                channel.interrupted().await;
            }
            if partial {
                let socket = channel.as_ref();
                socket.writable().await.unwrap();
                assert_eq!(socket.try_write(&[0, 0]).unwrap(), 2);
            }
        });
        let mut link = Link::open(client, service_uid(), None, station, &live)
            .await
            .unwrap();
        let op = if mutate {
            Command::Stop {}
        } else {
            Command::Routes {}
        };
        assert!(link.exchange(&op).await.is_err());
        peer.await.unwrap();
        assert!(link.channel.is_none());
        assert_eq!(
            link.parent_routes_eof, keep,
            "unread route reset lost its tail"
        );
        assert!(link.exchange(&Command::Routes {}).await.is_err());
    }
}

#[tokio::test]
async fn only_idle_routes_can_retain_a_tail_after_the_worker_exits() {
    for mutate in [true, false] {
        let live = Observed::default();
        let station = fresh().unwrap().uuid();
        let worker = fresh().unwrap().uuid();
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        let peer = tokio::spawn(async move {
            let mut channel = Control::negotiate(server, service_uid()).await.unwrap();
            channel.receive().await.unwrap();
            channel
                .send(&json!({"worker":worker,"bind":"127.0.0.1","turn":null}))
                .await
                .unwrap();
        });
        let mut link = Link::open(client, service_uid(), None, station, &live)
            .await
            .unwrap();
        // The authenticated peer is already gone before the next request.
        peer.await.unwrap();
        let op = if mutate {
            Command::Stop {}
        } else {
            Command::Routes {}
        };
        assert!(link.exchange(&op).await.is_err());
        assert!(link.channel.is_none());
        assert_eq!(
            link.parent_routes_eof, !mutate,
            "idle route close lost its tail"
        );
        assert!(link.exchange(&Command::Routes {}).await.is_err());
    }
}

#[tokio::test]
async fn only_authenticated_routes_frame_boundary_eof_can_detach_local_tails() {
    for (partial, mutate, expected) in [
        (false, false, true),
        (true, false, false),
        (false, true, false),
    ] {
        let live = Observed::default();
        let station = fresh().unwrap().uuid();
        let worker = fresh().unwrap().uuid();
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        let peer = tokio::spawn(async move {
            let mut channel = Control::negotiate(server, service_uid()).await.unwrap();
            channel.receive().await.unwrap();
            channel
                .send(&json!({"worker":worker,"bind":"127.0.0.1","turn":null}))
                .await
                .unwrap();
            let request = channel.receive().await.unwrap();
            assert_eq!(request.get("stop").is_some(), mutate);
            if partial {
                // Borrowing the real authenticated stream only in this malformed
                // fixture; do not let a partial reply advertise a clean close.
                let socket = channel.as_ref();
                socket.writable().await.unwrap();
                assert_eq!(socket.try_write(&[0, 0]).unwrap(), 2);
            }
        });
        let mut link = Link::open(client, service_uid(), None, station, &live)
            .await
            .unwrap();
        let op = if mutate {
            Command::Stop {}
        } else {
            Command::Routes {}
        };
        assert!(link.exchange(&op).await.is_err());
        assert!(link.channel.is_none());
        assert_eq!(link.parent_routes_eof, expected);
        assert!(link.exchange(&Command::Routes {}).await.is_err());
        peer.await.unwrap();
    }
}

/// Exercise the actual Supervisor owner of an already installed Pump. The
/// caller independently retains both worker media descriptors during this
/// RPC failure, making parent-first ordering deterministic.
pub(in crate::management::webrtc_session::gateway) async fn retire_test_parent_with_tail(
    station: &Arc<Engine>,
    pump: super::super::media::Pump,
    grant: super::super::Grant,
    keys: Arc<crate::link::session::status::ReceiveStatus>,
    partial: bool,
    idle: bool,
) -> (
    Arc<std::sync::atomic::AtomicBool>,
    tokio::task::JoinHandle<()>,
) {
    retire_test_parent_with_tail_accounts(station, pump, grant, keys, partial, idle, None).await
}

pub(in crate::management::webrtc_session::gateway) async fn retire_test_parent_with_tail_accounts(
    station: &Arc<Engine>,
    pump: super::super::media::Pump,
    grant: super::super::Grant,
    keys: Arc<crate::link::session::status::ReceiveStatus>,
    partial: bool,
    idle: bool,
    accounts: Option<Arc<Access>>,
) -> (
    Arc<std::sync::atomic::AtomicBool>,
    tokio::task::JoinHandle<()>,
) {
    use super::super::attachments::tests::installed_tail_fixture;
    use std::sync::atomic::Ordering;

    let live = station.modular_observed();
    let (client, server) = UnixStream::pair().unwrap();
    let station_id = grant.station;
    let worker = grant.worker;
    let peer = tokio::spawn(async move {
        let mut channel = Control::negotiate(server, service_uid()).await.unwrap();
        let start = channel.receive().await.unwrap();
        assert_eq!(start["station"], json!(station_id));
        channel
            .send(&json!({"worker":worker,"bind":"127.0.0.1","turn":null}))
            .await
            .unwrap();
        let refresh = channel.receive().await.unwrap();
        assert!(refresh.get("refresh").is_some());
        channel.send(&json!({"ok":true})).await.unwrap();
        if idle {
            return;
        }
        assert_eq!(channel.receive().await.unwrap(), json!({"routes":{}}));
        if partial {
            let socket = channel.as_ref();
            socket.writable().await.unwrap();
            assert_eq!(socket.try_write(&[0, 0]).unwrap(), 2);
        }
        // No further Install/Extend/route requests can occur on this stream.
    });
    let link = Link::open(client, service_uid(), None, station_id, &live)
        .await
        .unwrap();
    let mut remote = Remote::new(link);
    if accounts.is_some() {
        remote.refresh(&live, accounts.as_ref()).await.unwrap();
    }
    let (attachments, grants, closed, _) = installed_tail_fixture(pump, grant, keys, &live);
    remote.attachments = attachments;
    remote.grants = grants;
    let mut supervisor = supervisor(station);
    supervisor.accounts = accounts;
    if idle {
        // Finish Refresh and observe the worker's exit before the next poll.
        remote.refresh(&live, None).await.unwrap();
        peer.await.unwrap();
        supervisor.remote = Some(remote);
        assert!(supervisor.tick().await.is_err());
    } else {
        supervisor.remote = Some(remote);
        assert!(supervisor.tick().await.is_err());
        peer.await.unwrap();
    }
    supervisor.retire();
    assert!(
        supervisor.remote.is_none(),
        "dead worker must not retain renewable authority"
    );
    assert_eq!(supervisor.tails.len(), usize::from(!partial));
    assert_eq!(closed.load(Ordering::Acquire), partial);
    let reaped = closed.clone();
    let supervisor_guard = tokio::spawn(async move {
        while !reaped.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        drop(supervisor);
    });
    (closed, supervisor_guard)
}

fn supervisor(station: &Arc<Engine>) -> Supervisor {
    Supervisor {
        socket: Socket {
            path: Default::default(),
            uid: service_uid(),
            pid: std::process::id() as i32,
        },
        setup: Setup {
            station: Arc::downgrade(station),
            bind: "127.0.0.1".parse().unwrap(),
            turn: None,
        },
        boot: fresh().unwrap(),
        api: Arc::new(Api::with_webrtc("/api/v1", true).unwrap()),
        accounts: None,
        remote: None,
        tails: tokio::task::JoinSet::new(),
        attempts: Activations::default(),
        retry: Tick::now(),
    }
}

#[test]
fn full_queue_expiry_and_lost_browser_do_not_activate_a_worker() {
    with_station(|station| async move {
        let mut owner = supervisor(&station);
        let mut browser = browser_fixture();
        let path = format!("/api/v1/webrtc/ports/{LOCAL}/sessions/");
        let alice = Some(("alice", "alice"));
        let offer = Some(r#"{"direction":"receive_only","offer":"v=0"}"#);
        let (send, mut inbox) = mpsc::channel(1);
        let gateway = Gateway {
            send: Some(send),
            thread: None,
        };
        let (first, admitted) = browser.begin(alice, "POST", &path, offer);
        assert!(gateway.enqueue(admitted, true).is_none());
        let (second, admitted) = browser.begin(alice, "POST", &path, offer);
        let id = admitted.id;
        let rejected = gateway.enqueue(admitted, true).unwrap();
        assert_eq!(rejected.id, id);
        let mut expired = inbox.try_recv().unwrap();
        assert_ne!(expired.admitted.id, id);
        expired.until = Tick::now();
        let initial = owner.retry;
        owner.respond(expired).await;
        assert_eq!(first.wait_with_output().unwrap().stdout, b"503");
        assert_eq!(initial, owner.retry);
        drop(browser);
        let _ = second.wait_with_output().unwrap();
        assert!(!rejected.connection.is_alive());
        owner
            .respond(Request {
                admitted: rejected,
                present: true,
                until: Tick::now() + Duration::from_secs(3),
            })
            .await;
        assert_eq!(initial, owner.retry);
        assert!(owner.remote.is_none() && inbox.is_empty());
        drop(gateway);
        assert!(inbox.is_closed());
        owner.retire();
        assert!(owner.retry > initial);
        owner.tails.spawn(std::future::pending());
        owner.run(inbox).await;
    });
}

#[test]
fn activation_rejects_unexpected_bind_and_an_unconfirmed_routes_inventory() {
    use super::super::tests::replying_worker;

    with_station(|station| async move {
        let live = station.modular_observed();
        let mut owner = supervisor(&station);
        let path = std::env::temp_dir().join(format!("bind-{}.sock", owner.boot));
        owner.socket.path = path.clone();
        let listener = UnixListener::bind(&path).unwrap();
        let peer = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ch = Control::negotiate(stream, service_uid()).await.unwrap();
            let start = ch.receive().await.unwrap();
            assert_eq!(start["rtc"]["bind"], "127.0.0.1");
            ch.send(&json!({"worker":fresh().unwrap().uuid(),"bind":"::1","turn":null}))
                .await
                .unwrap();
        });
        assert!(matches!(
            owner.connect(&live).await,
            Err(Fault::Unavailable)
        ));
        peer.await.unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(owner.remote.is_none());

        let (remote, worker) = replying_worker(
            owner.boot.uuid(),
            &live,
            vec![
                ("refresh", json!({"ok":true})),
                ("routes", json!({"ok":true})),
            ],
        )
        .await;
        owner.remote = Some(remote);
        let (send, inbox) = mpsc::channel(1);
        let close = async move {
            worker.await.unwrap();
            drop(send);
        };
        tokio::join!(owner.run(inbox), close);
    });
}

#[test]
fn a_late_worker_reply_cannot_reuse_the_cancelled_control_channel() {
    with_station(|station| async move {
        let live = station.modular_observed();
        let mut owner = supervisor(&station);
        let (client, server) = UnixStream::pair().unwrap();
        let peer = tokio::spawn(async move {
            let mut ch = Control::negotiate(server, service_uid()).await.unwrap();
            ch.receive().await.unwrap();
            ch.send(&json!({"worker":fresh().unwrap().uuid(),"bind":"127.0.0.1","turn":null}))
                .await
                .unwrap();
            assert!(ch.receive().await.unwrap().get("refresh").is_some());
            // Keep the stream open until cancellation drops the unfinished RPC.
            assert!(ch.receive().await.is_err());
        });
        let link = Link::open(client, service_uid(), None, owner.boot.uuid(), &live)
            .await
            .unwrap();
        owner.remote = Some(Remote::new(link));
        let mut browser = browser_fixture();
        let path = format!("/api/v1/webrtc/ports/{LOCAL}/sessions/");
        let (client, admitted) = browser.begin(
            Some(("alice", "alice")),
            "POST",
            &path,
            Some(r#"{"direction":"receive_only","offer":"v=0"}"#),
        );
        owner
            .respond(Request {
                admitted,
                present: true,
                until: Tick::now() + Duration::from_millis(250),
            })
            .await;
        assert_eq!(client.wait_with_output().unwrap().stdout, b"503");
        assert!(owner.remote.is_none());
        timeout(Duration::from_secs(2), peer)
            .await
            .unwrap()
            .unwrap();
    });
}

#[test]
fn empty_routes_worker_disconnect_does_not_spawn_a_tail_owner() {
    check_empty_routes_retirement(false);
}

#[test]
fn empty_routes_worker_disconnect_retires_after_station_shutdown() {
    check_empty_routes_retirement(true);
}

fn check_empty_routes_retirement(shutdown: bool) {
    use super::super::tests::replying_worker;

    let after_stop = with_station(|station| async move {
        let live = station.modular_observed();
        let mut owner = supervisor(&station);
        let (remote, worker) = replying_worker(
            owner.boot.uuid(),
            &live,
            vec![
                ("refresh", json!({"ok":true})),
                ("routes", json!({"routes":[]})),
            ],
        )
        .await;
        owner.remote = Some(remote);
        owner.tick().await.unwrap();
        worker.await.unwrap();
        // The second poll is a normal read-only Routes request after a
        // successful refresh and empty inventory acknowledgement.
        assert!(owner.tick().await.is_err());
        assert!(owner.remote.as_ref().unwrap().link.parent_routes_eof);
        let retry = owner.retry;
        if shutdown {
            return Some((owner, retry));
        }
        owner.retire();
        assert!(owner.remote.is_none());
        assert!(owner.tails.is_empty());
        assert!(owner.retry > retry);
        None
    });
    if let Some((mut owner, retry)) = after_stop {
        // with_station completed its ordinary fixture stop and dropped
        // the actual global Engine owner before returning.
        assert!(owner.observed().is_err());
        owner.retire();
        assert!(owner.remote.is_none());
        assert!(owner.tails.is_empty());
        assert!(owner.retry > retry);
    }
}

#[test]
fn parent_retirement_rejects_a_changed_account_revision() {
    use super::super::tests::replying_worker;
    use std::io::{Read, Write};
    with_station(|station| async move {
        let live = station.modular_observed();
        let mut owner = supervisor(&station);
        let path = std::env::temp_dir().join(format!("rtc-policy-{}.sock", owner.boot));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let broker = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            peer.read_to_end(&mut request).unwrap();
            let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
            assert_eq!(request["op"], "policy-edit");
            peer.write_all(br#"{"result":{"updated":true}}"#).unwrap();
        });
        let config = serde_json::from_value(json!({
            "account_socket":path,
            "issuer":"https://fixture.local"
        }))
        .unwrap();
        let accounts = Arc::new(Access::new(config));
        owner.accounts = Some(accounts.clone());
        let revision = accounts.authority_revision();
        let (remote, worker) = replying_worker(
            owner.boot.uuid(),
            &live,
            vec![
                ("refresh", json!({"ok":true})),
                ("routes", json!({"routes":[]})),
            ],
        )
        .await;
        owner.remote = Some(remote);
        owner.tick().await.unwrap();
        worker.await.unwrap();
        assert!(owner.tick().await.is_err());
        assert!(owner.remote.as_ref().unwrap().link.parent_routes_eof);

        // A normal account policy change between the last observation and
        // retirement must invalidate the old owner's eligibility to detach tails.
        accounts.fixture_policy_edit(json!([])).unwrap();
        broker.join().unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(accounts.authority_revision(), revision + 1);
        owner.retire();
        assert!(owner.remote.is_none());
        assert!(owner.tails.is_empty());
    });
}

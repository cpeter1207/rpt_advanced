use super::*;

fn key() -> WireKey {
    WireKey {
        port: Uuid::from_u128(3),
        session: Uuid::from_u128(4),
        ice_generation: 1,
    }
}

#[test]
fn private_replies_require_one_bound_answer_or_a_known_failure() {
    let key = key();
    let binding = Uuid::from_u128(9);
    let reply = serde_json::json!({"session":{"binding":binding,"phase":"active","key":key,"answer":"v=0\r\n"}});
    let parse = |value: &serde_json::Value| decode(&serde_json::to_vec(value).unwrap());
    let Reply::Session(actual) = parse(&reply).unwrap() else {
        panic!()
    };
    assert!(actual.matches(key, binding));
    assert!(!actual.matches(
        WireKey {
            ice_generation: 2,
            ..key
        },
        binding
    ));
    assert!(!actual.matches(key, Uuid::from_u128(1)));
    assert!(matches!(actual.state,State::Active(answer) if answer.expose_bytes()==b"v=0\r\n"));
    for (field, value) in [
        ("phase", serde_json::json!("closed")),
        ("answer", serde_json::json!(null)),
        ("answer", serde_json::json!("")),
        ("binding", serde_json::json!(Uuid::nil())),
        ("extra", serde_json::json!(0)),
        ("phase", serde_json::json!("unknown")),
    ] {
        let mut altered = reply.clone();
        altered["session"][field] = value;
        assert!(parse(&altered).is_err(), "{field}");
    }
    assert!(matches!(
        decode(br#"{"fault":"forbidden"}"#),
        Ok(Reply::Fault(Fault::Forbidden))
    ));
    assert!(matches!(
        parse(&reply).unwrap().ok(),
        Err(Fault::Unavailable)
    ));
    assert!(matches!(
        Reply::Fault(Fault::Forbidden).ok(),
        Err(Fault::Forbidden)
    ));
    assert!(decode(br#"{"fault":"future"}"#).is_err());
    assert!(decode(br#"{"ok":true,"ok":true}"#).is_err());
    assert!(decode(br#"{"ok":false}"#).is_err());
}

#[test]
fn candidate_reply_preserves_end_marker_and_rejects_reordered_or_oversize_results() {
    let key = key();
    let decode_list = |items: serde_json::Value| {
        decode(
            &serde_json::to_vec(&serde_json::json!({"candidates":{"key":key,"items":items}}))
                .unwrap(),
        )
    };
    let Reply::Candidates(actual, items) =
        decode_list(serde_json::json!(["candidate:peer", null])).unwrap()
    else {
        panic!()
    };
    assert_eq!(actual, key);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].as_ref().unwrap().expose_bytes(), b"candidate:peer");
    assert!(items[1].is_none());
    assert!(decode_list(serde_json::json!([null, "candidate:late"])).is_err());
    assert!(decode_list(serde_json::json!(["x".repeat(MAX_CANDIDATE_BYTES + 1)])).is_err());
    assert!(decode_list(serde_json::json!(vec!["a"; MAX_CANDIDATES + 1])).is_err());
}

#[test]
fn station_grants_are_exactly_scoped_to_one_live_browser() {
    let (p, s) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let k = key();
    let mut decisions = Grants::default();
    let now = Instant::now();
    let binding = Uuid::from_u128(9);
    let route = Route {
        key: k,
        binding,
        direction: Direction::ReceiveOnly,
        station_generation: 41,
        endpoint: None,
    };
    let live = Observed {
        status_ready: true,
        active_revision: Some("current".into()),
        owners: [(k.port.into(), 41)].into(),
        ..Observed::default()
    };
    assert!(!decisions.permits(&route, &live, now));
    decisions
        .admit(
            &route,
            p,
            &super::super::fixture_browser_principals()[0],
            &live,
            now,
        )
        .unwrap();
    assert!(decisions.permits(&route, &live, now));
    for stale in [
        Route {
            station_generation: 42,
            ..route
        },
        Route {
            binding: s,
            ..route
        },
        Route {
            key: WireKey { port: s, ..k },
            ..route
        },
        Route {
            direction: Direction::Transceive,
            ..route
        },
        Route {
            key: WireKey {
                ice_generation: 2,
                ..k
            },
            ..route
        },
    ] {
        assert!(!decisions.permits(&stale, &live, now));
    }
    let changed = Observed {
        active_revision: Some("other".into()),
        ..live.clone()
    };
    assert!(!decisions.permits(&route, &changed, now));
    assert!(!decisions.permits(&route, &live, now + Duration::from_secs(61)));
    assert!(decisions.check_owner(k, s).is_err());
    decisions.check_owner(k, p).unwrap();
    decisions.close(k);
    assert!(!decisions.permits(&route, &live, now));
}

#[test]
fn inventories_require_an_array() {
    assert!(matches!(decode(br#"{"routes":[]}"#),Ok(Reply::Routes(routes)) if routes.is_empty()));
    assert!(decode(br#"{"routes":{}}"#).is_err());
}

fn visible(port: Uuid) -> Observed {
    Observed {
        status_ready: true,
        active_revision: Some("current".into()),
        owners: [(port.into(), 41)].into(),
        ..Observed::default()
    }
}

#[tokio::test]
async fn negotiated_worker_is_bound_to_a_station_and_receives_only_media_ownership() {
    use serde_json::json;
    let station = Uuid::from_u128(1);
    let port = key().port;
    let worker = Uuid::from_u128(2);
    let uid = rptadv_station_ipc::service_uid();
    let (station_sock, worker_sock) = tokio::net::UnixStream::pair().unwrap();
    let peer = tokio::spawn(async move {
        let mut peer = Control::negotiate(worker_sock, uid).await.unwrap();
        assert_eq!(
            peer.receive().await.unwrap(),
            json!({"rtc":{"version":1,"bind":"127.0.0.1","turn":null},"station":station,"active":{"status_ready":true,"active_revision":"current","owners":{port.to_string():41}}})
        );
        peer.send(&json!({"worker":worker,"bind":"127.0.0.1","turn":null}))
            .await
            .unwrap();
        assert_eq!(peer.receive().await.unwrap(), json!({"routes":{}}));
        peer.send(&json!({"routes":[]})).await.unwrap();
        assert_eq!(peer.receive().await.unwrap(), json!({"stop":{}}));
        peer.send(&json!({"ok":true})).await.unwrap();
    });
    let mut link = Link::open(station_sock, uid, None, station, &visible(port))
        .await
        .unwrap();
    assert_eq!(link.worker, worker);
    assert_eq!(link.station, station);
    assert!(link.bind.is_loopback());
    assert!(link.turn.is_none());
    let mut setup = super::dispatcher::Setup {
        station: std::sync::Weak::new(),
        bind: link.bind,
        turn: None,
    };
    assert!(setup.accepts(&link));
    setup.bind = "127.0.0.2".parse().unwrap();
    assert!(!setup.accepts(&link));
    setup.bind = link.bind;
    setup.turn = Some("turn-fixture".into());
    assert!(!setup.accepts(&link));
    assert!(
        matches!(link.exchange(&Command::Routes{}).await.unwrap(),Reply::Routes(v) if v.is_empty())
    );
    link.exchange(&Command::Stop {})
        .await
        .unwrap()
        .ok()
        .unwrap();
    peer.await.unwrap();
}

#[tokio::test]
async fn a_malformed_or_replayed_worker_hello_retires_the_link() {
    use serde_json::json;
    let station = Uuid::from_u128(1);
    let uid = rptadv_station_ipc::service_uid();
    for hello in [
        json!({"worker":Uuid::nil(),"bind":"127.0.0.1","turn":null}),
        json!({"worker":station,"bind":"127.0.0.1","turn":null}),
        json!({"worker":key().port,"auth":true}),
    ] {
        let (a, b) = tokio::net::UnixStream::pair().unwrap();
        let peer = tokio::spawn(async move {
            let mut ch = Control::negotiate(b, uid).await.unwrap();
            ch.receive().await.unwrap();
            ch.send(&hello).await.unwrap();
            assert!(ch.receive().await.is_err());
        });
        assert!(
            Link::open(a, uid, None, station, &visible(key().port))
                .await
                .is_err()
        );
        peer.await.unwrap();
    }
}

#[tokio::test]
async fn a_failed_exchange_cannot_be_replayed_on_the_same_connection() {
    use serde_json::json;
    let station = Uuid::from_u128(1);
    let worker = Uuid::from_u128(2);
    let uid = rptadv_station_ipc::service_uid();
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let peer = tokio::spawn(async move {
        let mut ch = Control::negotiate(b, uid).await.unwrap();
        ch.receive().await.unwrap();
        ch.send(&json!({"worker":worker,"bind":"127.0.0.1","turn":null}))
            .await
            .unwrap();
        assert_eq!(ch.receive().await.unwrap(), json!({"routes":{}}));
        ch.send(&json!({"ok":false})).await.unwrap();
        assert!(ch.receive().await.is_err());
    });
    let mut link = Link::open(a, uid, None, station, &visible(key().port))
        .await
        .unwrap();
    assert!(link.exchange(&Command::Routes {}).await.is_err());
    assert!(link.exchange(&Command::Stop {}).await.is_err());
    peer.await.unwrap();
}

#[tokio::test]
async fn a_station_descriptor_cannot_cross_a_worker_replacement() {
    use serde_json::json;
    let station = Uuid::from_u128(1);
    let worker = Uuid::from_u128(2);
    let uid = rptadv_station_ipc::service_uid();
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let grant = Grant {
        station,
        worker,
        endpoint: Uuid::from_u128(15),
        generation: 1,
        downlink: 0,
        uplink: 0,
        rate: 48_000,
        expires: now_ns() + 5_000_000_000,
    };
    let expected = grant.clone();
    let peer = tokio::spawn(async move {
        let mut ch = Control::negotiate(b, uid).await.unwrap();
        ch.receive().await.unwrap();
        ch.send(&json!({"worker":worker,"bind":"127.0.0.1","turn":null}))
            .await
            .unwrap();
        let packet = ch.receive().await.unwrap();
        assert_eq!(packet["install"]["key"], json!(key()));
        assert_eq!(packet["install"]["muted"], true);
        assert_eq!(
            packet["install"]["grant"]["endpoint"],
            json!(expected.endpoint)
        );
        let socket = ch.as_ref();
        let pair = socket
            .async_io(tokio::io::Interest::READABLE, || {
                sdk().unwrap().accept_offer(socket.as_fd(), &expected.pcm())
            })
            .await
            .unwrap();
        ch.send(&json!({"ok":true})).await.unwrap();
        assert_eq!(ch.receive().await.unwrap(), json!({"stop":{}}));
        ch.send(&json!({"ok":true})).await.unwrap();
        drop(pair);
    });
    let mut link = Link::open(a, uid, None, station, &visible(key().port))
        .await
        .unwrap();
    for invalid in [
        Grant {
            station: worker,
            ..grant.clone()
        },
        Grant {
            worker: station,
            ..grant.clone()
        },
    ] {
        assert!(link.install(key(), &invalid, true, false).await.is_err());
    }
    let ((_pump, audio), child) = link.install(key(), &grant, true, false).await.unwrap();
    assert!(child.is_none());
    assert!(audio.active(now_ns()));
    link.exchange(&Command::Stop {})
        .await
        .unwrap()
        .ok()
        .unwrap();
    peer.await.unwrap();
}

#[test]
fn the_same_session_cannot_be_renewed_by_another_browser_or_reuse_retired_ice() {
    let [browser, other] = super::super::fixture_browser_principals();
    let mut grants = Grants::default();
    let started = Instant::now();
    let first = key();
    let actor = Uuid::from_u128(13);
    let live = visible(first.port);
    let route = Route {
        key: first,
        binding: Uuid::from_u128(14),
        direction: Direction::Transceive,
        station_generation: 41,
        endpoint: None,
    };
    let unready = Observed {
        status_ready: false,
        ..live.clone()
    };
    let replaced = Observed {
        owners: [(first.port.into(), 42)].into(),
        ..live.clone()
    };
    for state in [&unready, &replaced] {
        assert!(matches!(
            grants.admit(&route, actor, &browser, state, started),
            Err(Fault::Forbidden)
        ));
    }
    for key in [
        WireKey {
            port: Uuid::nil(),
            ..first
        },
        WireKey {
            session: Uuid::nil(),
            ..first
        },
        WireKey {
            ice_generation: 0,
            ..first
        },
    ] {
        let invalid = Route { key, ..route };
        assert!(matches!(
            grants.admit(&invalid, actor, &browser, &live, started),
            Err(Fault::Unavailable)
        ));
    }
    assert!(matches!(
        grants.admit(&route, Uuid::nil(), &browser, &live, started),
        Err(Fault::Forbidden)
    ));
    for invalid in [
        Route {
            binding: Uuid::nil(),
            ..route
        },
        Route {
            station_generation: 0,
            ..route
        },
        Route {
            endpoint: Some(Uuid::from_u128(15)),
            ..route
        },
        Route {
            key: WireKey {
                ice_generation: 2,
                ..first
            },
            ..route
        },
    ] {
        assert!(matches!(
            grants.admit(&invalid, actor, &browser, &live, started),
            Err(Fault::Forbidden)
        ));
    }
    assert!(!grants.permits(&route, &live, started));
    grants
        .admit(&route, actor, &browser, &live, started)
        .unwrap();
    assert!(matches!(
        grants.browser(first.port, first.session, &other),
        Err(Fault::Forbidden)
    ));
    assert!(matches!(
        grants.admit(&route, actor, &other, &live, started),
        Err(Fault::Forbidden)
    ));
    for state in [&unready, &replaced] {
        assert!(!grants.permits(&route, state, started));
        assert!(matches!(
            grants.reauthorize(first, first, actor, state, started),
            Err(Fault::Gone)
        ));
    }
    assert!(matches!(
        grants.browser(actor, first.session, &browser),
        Err(Fault::Forbidden)
    ));
    let identity = grants.browser(first.port, first.session, &browser).unwrap();
    assert_eq!(identity.principal, actor);
    let next = WireKey {
        ice_generation: 2,
        ..first
    };
    let third = WireKey {
        ice_generation: 3,
        ..first
    };
    for changed in [
        WireKey {
            port: actor,
            ..next
        },
        WireKey {
            session: actor,
            ..next
        },
    ] {
        assert!(matches!(
            grants.reauthorize(first, changed, actor, &live, started),
            Err(Fault::Conflict)
        ));
    }
    assert!(
        grants
            .reauthorize(first, third, actor, &live, started)
            .is_err()
    );
    assert!(
        grants
            .reauthorize(first, next, Uuid::nil(), &live, started)
            .is_err()
    );
    grants
        .reauthorize(first, next, actor, &live, started + Duration::from_secs(2))
        .unwrap();
    assert!(!grants.permits(&route, &live, started));
    let successor = Route { key: next, ..route };
    grants.close(first);
    assert!(grants.permits(&successor, &live, started + Duration::from_secs(61)));
    assert!(
        grants
            .reauthorize(first, next, actor, &live, started)
            .is_err()
    );
    grants.close(next);
    assert!(!grants.permits(&successor, &live, started));
    assert!(
        grants
            .reauthorize(next, next, actor, &live, started)
            .is_err()
    );
    assert!(
        grants
            .browser(first.port, first.session, &browser)
            .unwrap()
            .closed
    );
    grants.expire(started + Duration::from_secs(63));
    assert!(matches!(
        grants.browser(first.port, first.session, &browser),
        Err(Fault::Missing)
    ));
}

#[test]
fn remote_gateway_fences_every_mutation_and_keeps_browser_identity_local() {
    use super::owner::Remote;
    use crate::management::{Api, Response, StatusCode};
    use serde_json::{Value, json};
    let run = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut browser = super::super::tests::browser_fixture();
    let api = Api::with_webrtc("/api/v1", true).unwrap();
    let k = key();
    let boot = super::super::fresh().unwrap();
    let port = k.port;
    let live = visible(port);
    let uid = rptadv_station_ipc::service_uid();
    let (mut owner,peer) = run.block_on(async {
        let (a,b)=tokio::net::UnixStream::pair().unwrap();
        let peer=tokio::spawn(async move {
            let mut worker=Control::negotiate(b,uid).await.unwrap();
            worker.receive().await.unwrap();
            worker.send(&json!({"worker":Uuid::from_u128(7),"bind":"127.0.0.1","turn":null})).await.unwrap();
            let mut principal=None;
            let mut key=k;
            for op in ["offer","get","candidates","candidate","renew","restart","close","close"] {
                let value=worker.receive().await.unwrap();
                let input=value.get(op).expect("exact operation");
                let token=input["principal"].as_str().unwrap().parse::<Uuid>().unwrap();
                assert!(!token.is_nil());
                assert_eq!(token,*principal.get_or_insert(token));
                assert!(!value.to_string().contains("first-browser"));
                if let Some(got)=input.get("key") { assert_eq!(got,&json!(key)); }
                let response=match op {
                  "candidates"|"candidate"=>json!({"candidates":{"key":key,"items":["candidate:local",null]}}),
                  _=>{
                  let phase=match op {
                     "offer"=>{assert_eq!(input,&json!({"principal":token,"port":port,"listen":true,"ptt":false,"direction":"receive_only","sdp":"v=0"}));"pending"},
                     "restart"=>{key.ice_generation+=1;"pending"},
                     "close"=>"closed",
                     _=>"active"
                  };
                  json!({"session":{"key":key,"binding":Uuid::from_u128(9),"phase":phase,"answer":(phase=="active").then_some("v=0\r\n")}})
                  }
                };
                worker.send(&response).await.unwrap();
            }
        });
        let link=Link::open(a,uid,None,boot.uuid(),&live).await.unwrap();
        (Remote::new(link),peer)
    });
    let mut call = |who, method, path: &str, body, status| {
        browser.request(who, method, path, body, |req| {
            let (route, params) = api.lookup(req.target.path()).unwrap();
            let result = run.block_on(owner.request(&req, route, params, &api, &live, None));
            let (code, data) = match result {
                Ok(reply) => {
                    let code = reply.status();
                    let data = serde_json::from_slice::<Value>(reply.body()).unwrap();
                    assert_eq!(reply.headers()["cache-control"], "no-store");
                    if code == StatusCode::CREATED {
                        assert_eq!(
                            reply.headers()["location"].to_str().unwrap(),
                            data["_links"]["self"]["href"].as_str().unwrap()
                        );
                    }
                    req.respond(reply);
                    (code, data)
                }
                Err(fault) => {
                    let code = fault.wire().0;
                    req.respond(Response::builder().status(code).body(Vec::new()).unwrap());
                    (code, Value::Null)
                }
            };
            assert_eq!(code, status);
            data
        })
    };
    let collection = format!("/api/v1/webrtc/ports/{port}/sessions/");
    let alice = Some(("first-browser", "first-browser"));
    let bob = Some(("second-browser", "second-browser"));
    call(
        alice,
        "GET",
        &collection,
        None,
        StatusCode::METHOD_NOT_ALLOWED,
    );
    let opened = call(
        alice,
        "POST",
        &collection,
        Some(r#"{"direction":"receive_only","offer":"v=0"}"#),
        StatusCode::CREATED,
    );
    let session = opened["_links"]["self"]["href"].as_str().unwrap();
    let candidates = opened["_links"]["rpt:webrtc-candidates"]["href"]
        .as_str()
        .unwrap();
    call(bob, "GET", session, None, StatusCode::FORBIDDEN);
    let stale = super::super::hal::session_location(&api, super::super::fresh().unwrap(), k.into());
    call(alice, "GET", &stale, None, StatusCode::GONE);
    call(
        alice,
        "PUT",
        candidates,
        Some("{}"),
        StatusCode::METHOD_NOT_ALLOWED,
    );
    assert_eq!(
        call(alice, "GET", session, None, StatusCode::OK)["phase"],
        "active"
    );
    let page = call(alice, "GET", candidates, None, StatusCode::OK);
    assert_eq!(page["candidates"][0]["candidate"], "candidate:local");
    let ice = Some(r#"{"ice_generation":"1","sequence":0,"candidate":"candidate:remote"}"#);
    call(alice, "POST", candidates, ice, StatusCode::OK);
    call(
        alice,
        "PUT",
        session,
        Some(r#"{"action":"renew","ice_generation":"1"}"#),
        StatusCode::OK,
    );
    let restarted = call(
        alice,
        "PUT",
        session,
        Some(r#"{"action":"restart","ice_generation":"1","offer":"v=0"}"#),
        StatusCode::OK,
    );
    assert_eq!(restarted["ice_generation"], "2");
    call(alice, "POST", candidates, ice, StatusCode::CONFLICT);
    let prior = opened["_links"]["rpt:close"]["href"].as_str().unwrap();
    let current = restarted["_links"]["rpt:close"]["href"].as_str().unwrap();
    call(alice, "DELETE", prior, None, StatusCode::CONFLICT);
    call(bob, "DELETE", current, None, StatusCode::FORBIDDEN);
    for _ in 0..2 {
        assert_eq!(
            call(alice, "DELETE", current, None, StatusCode::OK)["phase"],
            "closed"
        );
    }
    call(alice, "GET", candidates, None, StatusCode::GONE);
    call(
        alice,
        "PUT",
        session,
        Some(r#"{"action":"renew","ice_generation":"2"}"#),
        StatusCode::GONE,
    );
    run.block_on(peer).unwrap();
}

#[test]
fn supervision_messages_keep_the_same_worker_and_endpoint() {
    use serde_json::{json, to_value};
    let key = key();
    let port = key.port;
    let principal = Uuid::from_u128(17);
    let endpoint = Uuid::from_u128(18);
    let live = visible(port);
    assert_eq!(
        to_value(Command::Refresh {
            active: (&live).into()
        })
        .unwrap(),
        json!({"refresh":{"active":{"owners":{port.to_string():41},"status_ready":true,"active_revision":"current"}}})
    );
    assert_eq!(
        to_value(Command::Revalidate {
            principal,
            port,
            listen: false,
            ptt: false
        })
        .unwrap(),
        json!({"revalidate":{"principal":principal,"port":port,"listen":false,"ptt":false}})
    );
    assert_eq!(
        to_value(Command::Reject { key }).unwrap(),
        json!({"reject":{"key":key}})
    );
    assert_eq!(
        to_value(Command::Mute {
            key,
            endpoint,
            muted: true
        })
        .unwrap(),
        json!({"mute":{"key":key,"endpoint":endpoint,"muted":true}})
    );
    let worker = Uuid::from_u128(26);
    let station = Uuid::from_u128(13);
    let grant = Grant {
        station,
        worker,
        endpoint,
        generation: 2,
        downlink: 0,
        uplink: 0,
        rate: 48000,
        expires: 99,
    };
    assert_eq!(
        to_value(Command::Extend { key, grant }).unwrap(),
        json!({"extend":{"key":key,"grant":{"station":station,"worker":worker,"endpoint":endpoint,"generation":2,"downlink":0,"uplink":0,"rate":48000,"expires":99}}})
    );
}

#[tokio::test]
#[ignore = "requires the exact previously qualified local WebRTC gateway executable"]
async fn real_worker_keeps_station_session_identity_and_fails_closed_on_replacement() {
    use std::{
        os::{fd::OwnedFd, unix::net::UnixStream},
        process::{Child, Command as Process, Stdio},
    };
    use str0m::{
        channel::{ChannelConfig, Reliability},
        media::{Direction as BrowserDirection, MediaKind},
    };

    struct WorkerChild(Child);
    impl Drop for WorkerChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let binary = std::env::var_os("RPTADV_EXACT_RTC_GATEWAY").expect("qualified local RTC gateway");
    let uid = rptadv_station_ipc::service_uid();
    assert_ne!(uid, 0, "the fixture must run as a non-root station user");
    let account = std::fs::read_to_string("/etc/passwd").unwrap();
    let account = account
        .lines()
        .filter_map(|entry| {
            let mut parts = entry.split(':');
            let name = parts.next()?;
            let id = parts.nth(1)?.parse::<u32>().ok()?;
            (id == uid).then_some(name)
        })
        .next()
        .unwrap();
    let (station, worker) = UnixStream::pair().unwrap();
    station.set_nonblocking(true).unwrap();
    let mut child = WorkerChild(
        Process::new(binary)
            .arg(account)
            .stdin(Stdio::from(OwnedFd::from(worker)))
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let boot = Uuid::from_u128(51);
    let port = Uuid::from_u128(52);
    let principal = Uuid::from_u128(53);
    let live = visible(port);
    let station = tokio::net::UnixStream::from_std(station).unwrap();
    let mut link = Link::open(station, uid, Some(std::process::id() as i32), boot, &live)
        .await
        .unwrap();
    let original_worker = link.worker;
    let mut browser = rptadv_peer_support::webrtc::transport(Instant::now());
    let mut change = browser.sdp_api();
    change.add_media(
        MediaKind::Audio,
        BrowserDirection::RecvOnly,
        None,
        None,
        None,
    );
    for (label, ordered, reliability) in [
        ("control", true, Reliability::Reliable),
        (
            "timing",
            false,
            Reliability::MaxPacketLifetime { lifetime: 100 },
        ),
    ] {
        change.add_channel_with_config(ChannelConfig {
            label: label.to_owned(),
            protocol: rptadv_peer_support::webrtc::CHANNEL_PROTOCOL.into(),
            ordered,
            reliability,
            negotiated: None,
        });
    }
    let (offer, pending) = change.apply().unwrap();
    let offer = offer.to_sdp_string();
    let Reply::Session(created) = link
        .exchange(&Command::Offer {
            principal,
            port,
            listen: true,
            ptt: false,
            direction: Direction::ReceiveOnly,
            sdp: &offer,
        })
        .await
        .unwrap()
    else {
        panic!("station did not receive an admitted worker session")
    };
    assert_eq!(created.key.port, port);
    assert_eq!(created.key.ice_generation, 1);
    assert!(!created.binding.is_nil());
    let query = Command::Get {
        principal,
        port,
        session: created.key.session,
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let Reply::Session(current) = link.exchange(&query).await.unwrap() else {
                panic!("worker lost station-owned session")
            };
            assert!(current.matches(created.key, created.binding));
            if let State::Active(answer) | State::Pending(Some(answer)) = current.state {
                let answer = std::str::from_utf8(answer.expose_bytes()).unwrap();
                browser
                    .sdp_api()
                    .accept_answer(
                        pending,
                        str0m::change::SdpAnswer::from_sdp_string(answer).unwrap(),
                    )
                    .unwrap();
                break;
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(link.worker, original_worker);
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    assert!(link.exchange(&query).await.is_err());
    assert!(link.channel.is_none());
    assert!(link.exchange(&query).await.is_err());
}

pub(super) fn changed_issuer() -> std::sync::Arc<crate::management::access::Access> {
    // The previous issuer is rejected before contacting the broker.
    let provisioning = serde_json::from_value(serde_json::json!({
        "account_socket": "/unused/fixture-account.sock",
        "issuer": "https://other.fixture.local/realms/test"
    }))
    .unwrap();
    std::sync::Arc::new(crate::management::access::Access::new(provisioning))
}

fn active_route() -> Route {
    Route {
        key: key(),
        binding: Uuid::from_u128(9),
        direction: Direction::ReceiveOnly,
        station_generation: 41,
        endpoint: None,
    }
}

pub(super) async fn replying_worker(
    boot: Uuid,
    live: &Observed,
    script: Vec<(&'static str, serde_json::Value)>,
) -> (owner::Remote, tokio::task::JoinHandle<()>) {
    use serde_json::json;

    let uid = rptadv_station_ipc::service_uid();
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let peer = tokio::spawn(async move {
        let mut worker = Control::negotiate(b, uid).await.unwrap();
        assert_eq!(worker.receive().await.unwrap()["station"], json!(boot));
        worker
            .send(&json!({"worker":Uuid::from_u128(7),"bind":"127.0.0.1","turn":null}))
            .await
            .unwrap();
        for (name, response) in script {
            let op = worker.receive().await.unwrap();
            assert!(op.get(name).is_some(), "expected {name}");
            if name == "revalidate" {
                assert_eq!(op[name]["listen"], false);
                assert_eq!(op[name]["ptt"], false);
                assert_eq!(op[name]["principal"], json!(Uuid::from_u128(11)));
                assert_eq!(op[name]["port"], json!(key().port));
            }
            worker.send(&response).await.unwrap();
        }
    });
    let link = Link::open(a, uid, None, boot, live).await.unwrap();
    (owner::Remote::new(link), peer)
}

#[tokio::test]
async fn refresh_withdraws_stale_browser_authority_before_advertising_new_owners() {
    use serde_json::json;

    let [browser, _] = super::super::fixture_browser_principals();
    let route = active_route();
    let live = visible(route.key.port);
    let boot = Uuid::from_u128(6);
    let accounts = changed_issuer();
    for (next, access) in [
        (
            Observed {
                status_ready: false,
                ..live.clone()
            },
            None,
        ),
        (
            Observed {
                active_revision: Some("replacement".into()),
                ..live.clone()
            },
            None,
        ),
        (
            Observed {
                owners: [(route.key.port.into(), 42)].into(),
                ..live.clone()
            },
            None,
        ),
        (live.clone(), Some(&accounts)),
    ] {
        let ok = json!({"ok":true});
        let mut script = vec![("refresh", ok.clone()), ("revalidate", ok.clone())];
        if access.is_none() {
            script.push(("refresh", ok));
        }
        let (mut remote, peer) = replying_worker(boot, &live, script).await;
        remote.refresh(&live, None).await.unwrap();
        remote
            .grants
            .admit(&route, Uuid::from_u128(11), &browser, &live, Instant::now())
            .unwrap();
        remote.refresh(&next, access).await.unwrap();
        remote.refresh(&next, access).await.unwrap();
        assert!(remote.grants.0[&route.key.session].closed);
        assert!(!remote.grants.permits(&route, &live, Instant::now()));
        peer.await.unwrap();
    }
}

#[test]
fn signaling_faults_preserve_the_link_but_unbound_replies_retire_it() {
    use crate::management::{Api, Response};
    use serde_json::json;

    let run = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut browser = super::super::tests::browser_fixture();
    let boot = super::super::fresh().unwrap();
    let api = Api::with_webrtc("/api/v1", true).unwrap();
    let route = active_route();
    let live = visible(route.key.port);
    let k = route.key;
    let changed = WireKey {
        port: Uuid::from_u128(20),
        ..k
    };
    let collection = format!("/api/v1/webrtc/ports/{}/sessions/", k.port);
    let session = super::super::hal::session_location(&api, boot, k.into());
    let candidates = format!("{session}candidates/");
    let close = format!("{session}?ice_generation=1");
    let pending = |key: WireKey| json!({"session":{"key":key,"binding":route.binding,"phase":"pending","answer":null}});
    let fault = json!({"fault":"forbidden"});
    let offer = Some(r#"{"direction":"receive_only","offer":"v=0"}"#);
    let renew = Some(r#"{"action":"renew","ice_generation":"1"}"#);
    let bad = Fault::Unavailable;
    let denied = Fault::Forbidden;
    let other_ice = json!({"candidates":{"key":changed,"items":[]}});
    for (method, path, body, op, expected) in [
        (
            "POST",
            &collection,
            offer,
            Some(("offer", pending(changed))),
            bad,
        ),
        ("POST", &collection, offer, Some(("offer", pending(k))), bad),
        ("GET", &session, None, Some(("get", pending(changed))), bad),
        ("DELETE", &close, None, Some(("close", pending(k))), bad),
        (
            "GET",
            &session,
            None,
            Some(("get", json!({"ok":true}))),
            bad,
        ),
        ("GET", &session, None, Some(("get", fault.clone())), denied),
        (
            "GET",
            &candidates,
            None,
            Some(("candidates", fault)),
            denied,
        ),
        (
            "GET",
            &candidates,
            None,
            Some(("candidates", other_ice)),
            bad,
        ),
        ("PUT", &session, renew, None, denied),
    ] {
        let accounts = op.is_none().then(changed_issuer);
        let (mut remote, peer) = run.block_on(replying_worker(
            boot.uuid(),
            &live,
            op.into_iter().collect(),
        ));
        browser.request(Some(("alice", "alice")), method, path, body, |req| {
            remote
                .grants
                .admit(
                    &route,
                    Uuid::from_u128(11),
                    req.browser_principal().unwrap(),
                    &live,
                    Instant::now(),
                )
                .unwrap();
            let (resource, params) = api.lookup(req.target.path()).unwrap();
            let result = run.block_on(remote.request(
                &req,
                resource,
                params,
                &api,
                &live,
                accounts.as_ref(),
            ));
            let Err(error) = result else {
                panic!("unexpected successful {method} for {path}");
            };
            assert_eq!(error, expected);
            req.respond(
                Response::builder()
                    .status(error.wire().0)
                    .body(Vec::new())
                    .unwrap(),
            );
        });
        assert_eq!(remote.link.channel.is_some(), expected == Fault::Forbidden);
        assert_eq!(
            remote.grants.0[&k.session].closed,
            matches!(method, "DELETE" | "PUT")
        );
        run.block_on(peer).unwrap();
    }
}

#[tokio::test]
async fn install_receipt_without_native_attachment_retires_the_link() {
    use serde_json::json;
    let station = Uuid::from_u128(1);
    let worker = Uuid::from_u128(2);
    let uid = rptadv_station_ipc::service_uid();
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let grant = Grant {
        station,
        worker,
        endpoint: Uuid::from_u128(15),
        generation: 1,
        downlink: 0,
        uplink: 0,
        rate: 48_000,
        expires: now_ns() + 5_000_000_000,
    };
    let (done, wait) = tokio::sync::oneshot::channel();
    let endpoint = grant.endpoint;
    let peer = tokio::spawn(async move {
        let mut ch = Control::negotiate(b, uid).await.unwrap();
        ch.receive().await.unwrap();
        ch.send(&json!({"worker":worker,"bind":"127.0.0.1","turn":null}))
            .await
            .unwrap();
        let packet = ch.receive().await.unwrap();
        assert_eq!(packet["install"]["key"], json!(key()));
        assert_eq!(packet["install"]["grant"]["endpoint"], json!(endpoint));
        // A successful control receipt alone must not confirm the native offer.
        // Keep the control connection open, but do not attach its offered PCM.
        ch.send(&json!({"ok":true})).await.unwrap();
        wait.await.unwrap();
    });
    let mut link = Link::open(a, uid, None, station, &visible(key().port))
        .await
        .unwrap();
    assert!(matches!(
        link.install(key(), &grant, true, false).await,
        Err(Fault::Unavailable)
    ));
    assert!(link.channel.is_none());
    assert!(matches!(
        link.exchange(&Command::Routes {}).await,
        Err(Fault::Unavailable)
    ));
    done.send(()).unwrap();
    peer.await.unwrap();
}

#[tokio::test]
async fn native_gap86_routes_non_close_io_error_does_not_confirm_tail() {
    use serde_json::json;
    use tokio::io::AsyncReadExt;
    let mut socket = super::unconnected_test_stream();
    let error = tokio::time::timeout(Duration::from_secs(1), socket.read(&mut [0; 1]))
        .await
        .unwrap()
        .unwrap_err();
    assert_ne!(error.kind(), std::io::ErrorKind::BrokenPipe);
    let live = Observed::default();
    let station = Uuid::new_v4();
    let worker = Uuid::new_v4();
    let uid = rptadv_station_ipc::service_uid();
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    let peer = tokio::spawn(async move {
        let mut channel = Control::negotiate(b, uid).await.unwrap();
        channel.receive().await.unwrap();
        channel
            .send(&json!({"worker":worker,"bind":"127.0.0.1","turn":null}))
            .await
            .unwrap();
        assert!(channel.receive().await.is_err());
    });
    let mut link = Link::open(a, uid, None, station, &live).await.unwrap();
    super::ROUTES_SEND_TEST_FAULT.with(|slot| assert!(slot.borrow_mut().replace(error).is_none()));
    assert!(link.exchange(&Command::Routes {}).await.is_err());
    assert!(!link.parent_routes_eof);
    assert!(link.channel.is_none());
    peer.await.unwrap();
    eprintln!("ACTUAL_NON_CLOSE_ROUTES_ERROR_RETIRES_ONLY_CONNECTION");
}

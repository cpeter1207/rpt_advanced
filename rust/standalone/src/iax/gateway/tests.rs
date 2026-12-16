use super::*;

mod group;
mod product;
mod shared;
use rptadv_station_ipc::service_uid;
use std::{
    num::{NonZeroU16, NonZeroU64},
    path::PathBuf,
};
use tokio::net::UnixListener;

struct Socket(UnixListener, PathBuf);
impl Drop for Socket {
    fn drop(&mut self) {
        std::fs::remove_file(&self.1).unwrap();
    }
}

fn fixture() -> (Socket, Gateway) {
    let mut owner = Gateway::systemd();
    assert_eq!(
        owner.path,
        PathBuf::from("/run/rpt-advanced-asl-gateway.sock")
    );
    assert_eq!((owner.uid, owner.pid), (0, 1));
    assert!(!owner.station.is_nil());
    owner.path = std::env::temp_dir().join(format!("asl-{}", Uuid::new_v4().simple()));
    owner.uid = service_uid();
    owner.pid = std::process::id().try_into().unwrap();
    let server = Socket(UnixListener::bind(&owner.path).unwrap(), owner.path.clone());
    (server, owner)
}

fn selected(port: u16) -> Authority {
    Authority {
        station: [1; 16],
        account: [2; 16],
        generation: NonZeroU64::new(52).unwrap(),
        wire: NonZeroU64::new(716701).unwrap(),
        port: NonZeroU16::new(port).unwrap(),
    }
}

fn registration(credential: &SecretBytes) -> Registration<'_> {
    Registration {
        endpoint: "https://127.0.0.1/",
        interval_s: 60,
        record_version: [3; 16],
        credential,
    }
}

impl Socket {
    async fn hello(&self, hello: Value) -> Channel<LIMIT> {
        let mut control = Channel::negotiate(self.0.accept().await.unwrap().0, service_uid())
            .await
            .unwrap();
        control.send(&hello).await.unwrap();
        control
    }
    async fn request(&self, station: Uuid, register: bool) -> (Channel<LIMIT>, Value) {
        self.profile(station, register, false).await
    }
    async fn profile(
        &self,
        station: Uuid,
        register: bool,
        dial_only: bool,
    ) -> (Channel<LIMIT>, Value) {
        let worker = Uuid::new_v4();
        let mut header = json!({"worker":worker});
        if dial_only {
            header["role"] = json!("dial");
        }
        let mut control = self.hello(header).await;
        let body = control.receive().await.unwrap();
        let request = Uuid::parse_str(body["grant"]["request_id"].as_str().unwrap()).unwrap();
        assert!(!request.is_nil());
        let grant = json!({"worker":worker,"station":station,"request_id":request,
            "port_id":Uuid::from_bytes([1;16]),"account_id":Uuid::from_bytes([2;16]),"generation":52});
        let mut account = json!({"node":716701,"port":4569,"codecs":["ulaw","opus"]});
        if register {
            account["registrar"] = json!({"url":"https://127.0.0.1/","interval_s":60,
            "record_version":Uuid::from_bytes([3;16]),"credential_b64":STANDARD.encode(b"gateway-credential")});
        }
        assert_eq!(
            body,
            json!({"op":if dial_only{"prepare_dial"}else{"prepare"},"grant":grant,"account":account})
        );
        (control, grant)
    }
}

async fn command(control: &mut Channel<LIMIT>, op: &str, grant: &Value) {
    assert_eq!(
        control.receive().await.unwrap(),
        json!({"op":op,"grant":grant})
    );
}

async fn select(owner: Gateway, register: bool) -> io::Result<Prepared> {
    let credential = SecretBytes::new(b"gateway-credential".to_vec());
    owner
        .prepare(
            selected(4569),
            &["ulaw".into(), "opus".into()],
            register.then(|| registration(&credential)),
        )
        .await
}

#[tokio::test]
async fn registration_is_distinct_from_listener_activation_and_requires_matching_terminal_receipt()
{
    let (server, owner) = fixture();
    let station = owner.station;
    let task = tokio::spawn(async move {
        for register in [true, false] {
            let (mut control, grant) = server.request(station, register).await;
            control
                .send(&json!({"grant":grant,"state":"prepared"}))
                .await
                .unwrap();
            for (op, state) in [
                ("activate", "pending"),
                ("observe", "registered"),
                ("observe", "retry"),
            ] {
                command(&mut control, op, &grant).await;
                control.send(&json!({"grant":grant,"state":"active","registration":if register{state}else{"off"}})).await.unwrap();
            }
            command(&mut control, "withdraw", &grant).await;
            control
                .send(&json!({"grant":grant,"state":"withdrawn"}))
                .await
                .unwrap();
        }
        let (mut control, grant) = server.request(station, false).await;
        control
            .send(&json!({"grant":grant,"state":"prepared"}))
            .await
            .unwrap();
        command(&mut control, "withdraw", &grant).await;
        control
            .send(&json!({"grant":grant,"state":"withdrawn"}))
            .await
            .unwrap();
    });
    let mut owner = owner;
    for register in [true, false] {
        let prepared = select(owner, register).await.unwrap();
        let live = prepared.activate().await.unwrap();
        assert_eq!(
            live.registration(),
            register.then_some(RegistrarState::Pending)
        );
        let live = live.observe().await.unwrap();
        assert_eq!(
            live.registration(),
            register.then_some(RegistrarState::Registered)
        );
        let live = live.observe().await.unwrap();
        assert_eq!(
            live.registration(),
            register.then_some(RegistrarState::Retry)
        );
        owner = live.withdraw().await.unwrap();
        assert_eq!(owner.station, station);
    }
    let released = select(owner, false)
        .await
        .unwrap()
        .withdraw()
        .await
        .unwrap();
    assert_eq!(released.station, station);
    task.await.unwrap();
}

#[tokio::test]
async fn unauthenticated_or_ambiguous_preparation_never_authorizes_activation() {
    for by_uid in [true, false] {
        let (server, mut owner) = fixture();
        if by_uid {
            owner.uid ^= 1;
        } else {
            owner.pid ^= 1;
        }
        assert_eq!(
            select(owner, false).await.err().unwrap().kind(),
            ErrorKind::PermissionDenied
        );
        let (mut socket, _) = server.0.accept().await.unwrap();
        let mut data = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut socket, &mut data)
            .await
            .unwrap();
        assert!(data.is_empty());
    }
    for hello in [
        json!({"worker":Uuid::nil()}),
        json!({"worker":Uuid::new_v4(),"x":0}),
        json!({"worker":"invalid"}),
    ] {
        let (server, owner) = fixture();
        let task = tokio::spawn(async move {
            let mut control = server.hello(hello).await;
            assert_eq!(
                control.receive().await.unwrap_err().kind(),
                ErrorKind::UnexpectedEof
            );
        });
        assert!(select(owner, true).await.is_err());
        task.await.unwrap();
    }
    for fault in [
        "prepare",
        "activate",
        "registration",
        "wrong-owner",
        "observe",
        "withdraw",
        "lost",
    ] {
        let (server, owner) = fixture();
        let station = owner.station;
        let task = tokio::spawn(async move {
            let (mut control, grant) = server.request(station, true).await;
            for (op, state) in [
                ("prepare", "prepared"),
                ("activate", "active"),
                ("observe", "active"),
                ("withdraw", "withdrawn"),
            ] {
                if op != "prepare" {
                    command(&mut control, op, &grant).await;
                }
                let mut ack = json!({"grant":grant,"state":state});
                if state == "active" {
                    ack["registration"] = json!("pending");
                }
                if op == fault {
                    ack["grant"]["generation"] = json!(51);
                }
                if op == "activate" {
                    match fault {
                        "lost" => return,
                        "registration" => ack["registration"] = json!("untrusted"),
                        "wrong-owner" => ack["registration"] = json!("off"),
                        _ => {}
                    }
                }
                control.send(&ack).await.unwrap();
                if op == fault
                    || (op == "activate" && matches!(fault, "registration" | "wrong-owner"))
                {
                    assert_eq!(
                        control.receive().await.unwrap_err().kind(),
                        ErrorKind::UnexpectedEof
                    );
                    return;
                }
            }
        });
        let attempt = async {
            select(owner, true)
                .await?
                .activate()
                .await?
                .observe()
                .await?
                .withdraw()
                .await
        };
        assert!(attempt.await.is_err(), "{fault}");
        task.await.unwrap();
    }
}

#[test]
fn oversized_or_unbound_selections_cannot_yield_a_frame() {
    let mut bytes = [0u8; LIMIT as usize];
    let order = ["ulaw".into()];
    let secret = SecretBytes::new(vec![42; 4097]);
    let encode = |a, codecs: &[String], r: Option<Registration<'_>>, buf: &mut [u8]| {
        frame(a, codecs, r, &json!({}), Preparation::Account, buf)
    };
    let account = selected(4569);
    for broken in [
        Authority {
            station: [0; 16],
            ..account
        },
        Authority {
            account: [0; 16],
            ..account
        },
    ] {
        assert!(encode(broken, &order, None, &mut bytes).is_err());
    }
    assert!(encode(account, &[], None, &mut bytes).is_err());
    assert!(encode(account, &order, Some(registration(&secret)), &mut bytes).is_err());
    // Every possible truncation, including during metadata and before the closing bytes.
    let short = SecretBytes::new(vec![42]);
    let registrar = registration(&short);
    let complete = encode(account, &order, Some(registrar), &mut bytes).unwrap();
    for limit in 0..complete {
        assert!(encode(account, &order, Some(registrar), &mut bytes[..limit]).is_err());
    }
    let success = SecretBytes::new(vec![42; 4096]);
    let normal = registration(&success);
    let size = encode(account, &order, Some(normal), &mut bytes).unwrap();
    assert!(encode(account, &order, Some(normal), &mut bytes[..size - 1]).is_err());
    assert!(encode(account, &order, Some(normal), &mut bytes[..size]).is_ok());
    assert!(
        encode(
            account,
            &order,
            Some(Registration {
                record_version: [0; 16],
                ..normal
            }),
            &mut bytes
        )
        .is_err()
    );
    let empty = SecretBytes::new(vec![]);
    assert!(encode(account, &order, Some(registration(&empty)), &mut bytes).is_err());
}

#[tokio::test]
async fn station_rechecks_a_fresh_dial_before_offering_its_pcm_descriptor() {
    use rptadv_gateway_pcm::{Grant, Worker, now_ns};
    for fault in [
        "expired",
        "oversized",
        "wrong-rate",
        "before",
        "answer",
        "unknown-codec",
        "stale-grant",
        "receipt",
        "after",
        "refuse",
        "success",
    ] {
        let (server, owner) = fixture();
        let station = owner.station;
        let expires = if fault == "expired" {
            0
        } else {
            now_ns() + 5_000_000_000
        };
        let address = "127.0.0.1:4570".parse().unwrap();
        let task = tokio::spawn(async move {
            let (mut control, grant) = server.request(station, false).await;
            control
                .send(&json!({"grant":grant,"state":"prepared"}))
                .await
                .unwrap();
            command(&mut control, "activate", &grant).await;
            control
                .send(&json!({"grant":grant,"state":"active","registration":"off"}))
                .await
                .unwrap();
            if matches!(fault, "before" | "expired" | "oversized") {
                assert_eq!(
                    control.receive().await.unwrap_err().kind(),
                    ErrorKind::UnexpectedEof
                );
                return;
            }
            let request = control.receive().await.unwrap();
            let endpoint: Uuid =
                serde_json::from_value(request["op"]["dial"]["endpoint"].clone()).unwrap();
            assert!(!endpoint.is_nil());
            assert_eq!(
                request,
                json!({"grant":grant,"op":{"dial":{
                    "endpoint":endpoint,"sequence":1,"destination":"716799","address":address,
                    "expires":expires,"jitter_ms":[20,40,100]
                }}})
            );
            let mut result =
                json!({"grant":grant,"endpoint":endpoint,"sequence":1,"state":"refused"});
            if fault != "refuse" {
                result["state"] = json!("answered");
                result["codec"] = json!(if fault == "unknown-codec" {
                    "other"
                } else {
                    "ulaw"
                });
                result["rate"] = json!(if fault == "wrong-rate" { 0 } else { 8000 });
                if fault == "stale-grant" {
                    result["sequence"] = json!(0);
                }
            }
            control.send(&result).await.unwrap();
            if matches!(
                fault,
                "answer" | "unknown-codec" | "stale-grant" | "wrong-rate"
            ) {
                assert_eq!(
                    control.receive().await.unwrap_err().kind(),
                    ErrorKind::UnexpectedEof
                );
                return;
            }
            if fault != "refuse" {
                let attachment = Grant {
                    station,
                    worker: serde_json::from_value(grant["worker"].clone()).unwrap(),
                    endpoint,
                    generation: 1,
                    downlink: 0,
                    uplink: 0,
                    rate: 8000,
                    expires,
                };
                let socket = control.as_ref();
                let (_transport, _queue) = socket
                    .async_io(tokio::io::Interest::READABLE, || {
                        Worker::accept_offer(socket, attachment.clone())
                    })
                    .await
                    .unwrap();
                result["state"] = json!("attached");
                if fault == "receipt" {
                    result["endpoint"] = json!(Uuid::new_v4());
                }
                control.send(&result).await.unwrap();
            }
            if matches!(fault, "after" | "receipt") {
                assert_eq!(
                    control.receive().await.unwrap_err().kind(),
                    ErrorKind::UnexpectedEof
                );
                return;
            }
            command(&mut control, "withdraw", &grant).await;
            control
                .send(&json!({"state":"withdrawn","grant":grant}))
                .await
                .unwrap();
        });
        let active = select(owner, false)
            .await
            .unwrap()
            .activate()
            .await
            .unwrap();
        let oversized = "7".repeat(64);
        let mut current = 0;
        let outcome = active
            .dial(
                Dial {
                    address,
                    destination: if fault == "oversized" {
                        &oversized
                    } else {
                        "716799"
                    },
                    expires,
                    jitter_ms: [20, 40, 100],
                },
                || {
                    current += 1;
                    !matches!(
                        (fault, current),
                        ("before", 1) | ("answer", 2) | ("after", 3)
                    )
                },
            )
            .await;
        if matches!(fault, "success" | "refuse") {
            let (live, peer) = outcome.unwrap();
            assert_eq!(peer.is_some(), fault == "success");
            if let Some(leg) = peer {
                assert_eq!(leg.rate, 8000);
                assert_eq!(leg.codec, "ulaw");
                assert_eq!(leg.generation, 1);
                assert!(!leg.endpoint.is_nil());
                assert_eq!(current, 3);
            }
            live.withdraw().await.unwrap();
        } else {
            assert!(outcome.is_err(), "{fault}");
        }
        task.await.unwrap();
    }
}

#[tokio::test]
async fn every_incoming_endpoint_requires_a_fresh_station_proof() {
    use rptadv_gateway_pcm::{Grant, Worker, now_ns};
    for mode in [
        "expired",
        "idle",
        "busy",
        "paused",
        "bad-ready",
        "bad-peer",
        "oversized",
        "source",
        "stale",
        "deny",
        "false-answer",
        "allowed-refused",
        "authority-lost",
        "success",
        "events",
        "missing-events",
        "scheduled",
        "downgrade",
        "future",
    ] {
        let scheduled = matches!(mode, "scheduled" | "downgrade" | "future");
        let events = scheduled || matches!(mode, "events" | "missing-events");
        let (socket, owner) = fixture();
        let station = owner.station;
        let expires = if mode == "expired" {
            0
        } else {
            now_ns() + 8_000_000_000
        };
        let task = tokio::spawn(async move {
            let (mut control, grant) = socket.request(station, false).await;
            control
                .send(&json!({"grant":grant,"state":"prepared"}))
                .await
                .unwrap();
            command(&mut control, "activate", &grant).await;
            control
                .send(&json!({"grant":grant,"state":"active","registration":"off"}))
                .await
                .unwrap();
            if mode == "expired" {
                assert!(control.receive().await.is_err());
                return;
            }
            let pending = control.receive().await.unwrap();
            let endpoint: Uuid =
                serde_json::from_value(pending["op"]["listen"]["endpoint"].clone()).unwrap();
            let mut expected = json!({"grant":grant,"op":{"listen":{
                "endpoint":endpoint,"sequence":1,"expires":expires,"jitter_ms":[20,40,100]
            }}});
            if events {
                expected["op"]["listen"]["events"] =
                    json!(if scheduled { "asl-v2" } else { "asl-v1" });
            }
            assert_eq!(pending, expected);
            let mut response =
                json!({"grant":grant,"endpoint":endpoint,"sequence":1,"state":"listening"});
            if mode == "busy" {
                response["state"] = json!("refused");
                control.send(&response).await.unwrap();
                return;
            }
            if mode == "bad-ready" {
                response["sequence"] = json!(2);
            }
            control.send(&response).await.unwrap();
            if mode == "bad-ready" {
                assert!(control.receive().await.is_err());
                return;
            }
            if mode != "idle" {
                let mut ask = response.clone();
                ask["state"] = json!("authorize");
                ask["remote"] = json!("716799");
                ask["source"] = json!("127.0.0.1");
                match mode {
                    "bad-peer" => ask["remote"] = json!("71679?"),
                    "oversized" => ask["remote"] = json!("9".repeat(64)),
                    "source" => ask["source"] = json!("unverified.invalid"),
                    "stale" => ask["grant"]["generation"] = json!(53),
                    _ => {}
                }
                control.send(&ask).await.unwrap();
                if matches!(
                    mode,
                    "bad-peer" | "oversized" | "source" | "stale" | "paused"
                ) {
                    assert!(control.receive().await.is_err());
                    return;
                }
                ask["state"] = json!(if matches!(mode, "deny" | "false-answer") {
                    "deny"
                } else {
                    "allow"
                });
                assert_eq!(control.receive().await.unwrap(), ask);
            }
            if events || matches!(mode, "success" | "authority-lost" | "false-answer") {
                response["state"] = json!("answered");
                response["codec"] = json!("ulaw");
                response["rate"] = json!(8000);
                if mode == "events" || mode == "downgrade" {
                    response["events"] = json!("asl-v1");
                } else if scheduled {
                    response["events"] = json!("asl-v2");
                    response["origin_ns"] =
                        json!(if mode == "future" { expires } else { now_ns() });
                }
            } else {
                response["state"] = json!("refused");
            }
            control.send(&response).await.unwrap();
            if matches!(
                mode,
                "false-answer" | "authority-lost" | "missing-events" | "downgrade" | "future"
            ) {
                assert!(control.receive().await.is_err());
                return;
            }
            if matches!(mode, "success" | "events" | "scheduled") {
                let attachment = Grant {
                    station,
                    worker: serde_json::from_value(grant["worker"].clone()).unwrap(),
                    endpoint,
                    generation: 1,
                    expires,
                    rate: 8000,
                    uplink: 0,
                    downlink: 0,
                };
                let _peer = control
                    .as_ref()
                    .async_io(tokio::io::Interest::READABLE, || {
                        Worker::accept_offer(control.as_ref(), attachment.clone())
                    })
                    .await
                    .unwrap();
                response["state"] = json!("attached");
                control.send(&response).await.unwrap();
                command(&mut control, "withdraw", &grant).await;
                control
                    .send(&json!({"state":"withdrawn","grant":grant}))
                    .await
                    .unwrap();
            }
        });
        let active = select(owner, false)
            .await
            .unwrap()
            .activate()
            .await
            .unwrap();
        let active = if scheduled {
            active.with_scheduled()
        } else if events {
            active.with_events()
        } else {
            active
        };
        let mut checked = 0;
        let mut calls = 0;
        let outcome = active
            .listen(
                [20, 40, 100],
                expires,
                |caller| {
                    assert_eq!(caller.remote, "716799");
                    assert_eq!(caller.source.to_string(), "127.0.0.1");
                    calls += 1;
                    async move {
                        if mode == "paused" {
                            std::future::pending::<()>().await;
                        }
                        (!matches!(mode, "deny" | "false-answer")).then_some(99u64)
                    }
                },
                |proof| {
                    assert_eq!(*proof, 99);
                    checked += 1;
                    !(mode == "authority-lost" && checked == 2)
                },
            )
            .await;
        match mode {
            "success" | "events" | "scheduled" => {
                let (active, proof) = outcome.unwrap();
                let (peer, token) = proof.unwrap();
                assert_eq!(peer.signals.is_some(), events);
                assert_eq!(peer.scheduled.is_some(), scheduled);
                assert_eq!((peer.rate, token, checked), (8000, 99, 3));
                active.withdraw().await.unwrap();
            }
            "busy" | "idle" | "deny" | "allowed-refused" => assert!(outcome.unwrap().1.is_none()),
            _ => assert!(outcome.is_err(), "{mode}"),
        }
        assert_eq!(
            calls,
            usize::from(matches!(
                mode,
                "paused"
                    | "deny"
                    | "allowed-refused"
                    | "false-answer"
                    | "authority-lost"
                    | "success"
                    | "events"
                    | "missing-events"
                    | "scheduled"
                    | "future"
                    | "downgrade"
            ))
        );
        task.await.unwrap();
    }
}

#[tokio::test]
async fn only_the_exact_live_attachment_is_kept_until_its_route_or_owner_ends() {
    use rptadv_gateway_pcm::{Grant, Worker, now_ns};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    async fn one(fault: &'static str) {
        let editing = fault.starts_with("edit");
        let managed = fault == "lease-lost";
        let (server, mut owner) = fixture();
        owner.dial_only = managed;
        let station = owner.station;
        let expires = now_ns()
            + if managed {
                1_500_000_000
            } else {
                20_000_000_000
            };
        let active = Arc::new(AtomicBool::new(false));
        let witness = active.clone();
        let task = tokio::spawn(async move {
            let (mut control, grant) = server.profile(station, false, managed).await;
            control
                .send(&json!({"grant":grant,"state":"prepared"}))
                .await
                .unwrap();
            command(&mut control, "activate", &grant).await;
            control
                .send(&json!({"grant":grant,"state":"active","registration":"off"}))
                .await
                .unwrap();
            let req = control.receive().await.unwrap();
            let endpoint: Uuid =
                serde_json::from_value(req["op"]["dial"]["endpoint"].clone()).unwrap();
            let mut answer = json!({"state":"answered","endpoint":endpoint,"grant":grant,"sequence":1,"codec":"ulaw","rate":8000});
            if fault == "renewed" {
                assert_eq!(req["op"]["dial"]["events"], "asl-v1");
                answer["events"] = json!("asl-v1");
            } else if editing || managed {
                assert_eq!(req["op"]["dial"]["events"], "asl-v2");
                answer["events"] = json!("asl-v2");
                answer["origin_ns"] = json!(now_ns());
            }
            if managed {
                assert_eq!(req["op"]["dial"]["lease"], "supervised");
                answer["lease"] = json!("supervised");
            }
            control.send(&answer).await.unwrap();
            let attachment = Grant {
                station,
                worker: serde_json::from_value(grant["worker"].clone()).unwrap(),
                endpoint,
                generation: 1,
                rate: 8000,
                uplink: 0,
                downlink: 0,
                expires: if managed { u64::MAX } else { expires },
            };
            let socket = control.as_ref();
            let (transport, mut audio) = socket
                .async_io(tokio::io::Interest::READABLE, || {
                    Worker::accept_offer(socket, attachment.clone())
                })
                .await
                .unwrap();
            answer["state"] = json!("attached");
            control.send(&answer).await.unwrap();
            if fault == "foreign" {
                assert!(control.receive().await.is_err());
                return;
            }
            let pump = tokio::spawn(transport.run());
            let now = now_ns();
            assert!(audio.publish(now, 0, now + 180_000_000, &[0.35; 160]));
            while !witness.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            if fault == "owner-lost" {
                pump.abort();
                return;
            }
            if editing {
                for (id, tuple) in [(1, [30, 50, 150]), (2, [20, 40, 100])] {
                    let mut edit =
                        json!({"id":id,"sequence":1,"endpoint":endpoint,"jitter_ms":tuple});
                    assert_eq!(
                        control.receive().await.unwrap(),
                        json!({"op":{"playout":edit},"grant":grant})
                    );
                    if fault == "edit-lost" {
                        return;
                    }
                    if fault == "edit-foreign" {
                        edit["endpoint"] = json!(Uuid::new_v4());
                    }
                    let state = if fault == "edit-refused" && id == 1 {
                        "refused"
                    } else {
                        "applied"
                    };
                    control
                        .send(&json!({"grant":grant,"playout":edit,"state":state}))
                        .await
                        .unwrap();
                    if fault == "edit-foreign" {
                        assert!(control.receive().await.is_err());
                        return;
                    }
                }
            }
            command(&mut control, "observe", &grant).await;
            if fault == "stalled" || managed {
                assert!(control.receive().await.is_err());
            } else {
                if fault == "renewed" {
                    control
                        .send(&json!({"grant":grant,"state":"active","registration":"off"}))
                        .await
                        .unwrap();
                    // The next heartbeat proves the first reply was processed.
                    // Revoking immediately after send races that outstanding read.
                    command(&mut control, "observe", &grant).await;
                }
                if matches!(fault, "during" | "renewed") {
                    // Observe is in flight. Revoke the local route first.
                    // The media descriptor must close before this receipt arrives.
                    witness.store(false, Ordering::Release);
                    let deadline = std::time::Instant::now() + Duration::from_secs(1);
                    while audio.active(now_ns()) {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "route stayed active until receipt"
                        );
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                }
                control
                    .send(&json!({"grant":grant,"state":"active","registration":"off"}))
                    .await
                    .unwrap();
                command(&mut control, "withdraw", &grant).await;
                control
                    .send(&json!({"grant":grant,"state":"withdrawn"}))
                    .await
                    .unwrap();
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), pump)
                .await
                .unwrap();
            assert!(!audio.active(now_ns()));
        });
        let live = select(owner, false)
            .await
            .unwrap()
            .activate()
            .await
            .unwrap();
        let live = if fault == "renewed" {
            live.with_events()
        } else if editing || managed {
            live.with_scheduled()
        } else {
            live
        };
        let (live, leg) = live
            .dial(
                Dial {
                    address: "127.0.0.1:4570".parse().unwrap(),
                    destination: "716799",
                    jitter_ms: [20, 40, 100],
                    expires,
                },
                || true,
            )
            .await
            .unwrap();
        let mut leg = leg.unwrap();
        if fault == "foreign" {
            leg.endpoint = Uuid::new_v4();
        }
        let mut received = 0;
        let mut ring = None;
        let counter = &mut received;
        let shared = &mut ring;
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            live.supervise(leg, |mut route| async move {
                assert_eq!(route.generation, 1);
                assert_eq!(
                    route.signals.is_some(),
                    fault == "renewed" || editing || managed
                );
                assert_eq!(route.scheduled.is_some(), editing || managed);
                assert_eq!(route.playout.is_some(), editing || managed);
                assert_eq!((route.rate, route.codec.as_str()), (8000, "ulaw"));
                assert!(!route.endpoint.is_nil());
                let audio = shared.insert(route.audio);
                loop {
                    if let Some(block) = audio.receive(now_ns()) {
                        assert_eq!(block.samples(), [0.35; 160]);
                        *counter += 1;
                        active.store(true, Ordering::Release);
                        if editing && let Some(control) = &mut route.playout {
                            for (index, [min, target, max]) in
                                [[30, 50, 150], [20, 40, 100]].into_iter().enumerate()
                            {
                                let receipt = control
                                    .request(
                                        crate::iax::playout::Delays::new(min, target, max).unwrap(),
                                    )
                                    .unwrap();
                                while receipt.applied().is_none() {
                                    tokio::time::sleep(Duration::from_millis(2)).await;
                                }
                                assert_eq!(
                                    receipt.applied(),
                                    Some(index != 0 || fault != "edit-refused")
                                );
                            }
                            break;
                        }
                    }
                    if *counter > 0
                        && (fault == "route-cancelled" || !active.load(Ordering::Acquire))
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(received, usize::from(fault != "foreign"));
        if let Some(mut audio) = ring {
            assert!(!audio.active(now_ns()));
            assert!(audio.receive(now_ns()).is_none());
        }
        if matches!(
            fault,
            "route-cancelled" | "renewed" | "during" | "edit" | "edit-refused"
        ) {
            result.unwrap().withdraw().await.unwrap();
        } else {
            assert!(result.is_err(), "{fault}");
        }
        task.await.unwrap();
    }
    tokio::join!(
        one("foreign"),
        one("route-cancelled"),
        one("owner-lost"),
        one("renewed"),
        one("during"),
        one("stalled"),
        one("lease-lost"),
        one("edit"),
        one("edit-refused"),
        one("edit-foreign"),
        one("edit-lost"),
    );
}

#[tokio::test]
async fn digits_have_one_exact_live_receipt_and_remote_state_never_becomes_a_command() {
    use rptadv_gateway_pcm::{Event, Grant, Kind, Worker, now_ns};
    let (station, gateway) = UnixStream::pair().unwrap();
    let expires = now_ns() + 5_000_000_000;
    let attachment = Grant {
        station: Uuid::new_v4(),
        worker: Uuid::new_v4(),
        endpoint: Uuid::new_v4(),
        generation: 1,
        downlink: 0,
        uplink: 0,
        rate: 8000,
        expires,
    };
    let offer = attachment.offer(&station).unwrap();
    let (mut remote, _peer) = Worker::accept_offer(&gateway, attachment).unwrap();
    let (mut owner, _local) = offer.confirm().unwrap();
    let mut source = remote.events().unwrap();
    let mut signals = Signals::new(owner.events().unwrap());
    let tx = tokio::spawn(owner.run());
    let rx = tokio::spawn(remote.run());
    let now = now_ns();
    assert!(signals.digit(now, b'Z', expires).is_none());
    assert!(signals.digit(now, b'7', now).is_none());
    assert_eq!(signals.digit(now, b'7', expires), Some(1));
    assert!(signals.digit(now, b'8', expires).is_none());
    let expected = Event {
        kind: Kind::Digit(b'7'),
        token: 1,
        expires,
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(source.receive(now_ns()), Some(expected));
    for (kind, token) in [
        (Kind::Digit(b'9'), 1),
        (Kind::Key(true), 1),
        (Kind::Key(false), 2),
        (Kind::Audio(true), 3),
        (Kind::DigitReceipt(false), 1),
    ] {
        let event = Event {
            kind,
            token,
            expires,
        };
        assert!(source.send(now_ns(), event));
        tokio::time::sleep(Duration::from_millis(15)).await;
        let expected = (!matches!(kind, Kind::Audio(_))).then_some(event);
        assert_eq!(signals.receive(now_ns()), expected);
    }
    assert_eq!(signals.digit(now_ns(), b'*', expires), Some(2));
    for (token, deadline) in [(2, expires - 1), (3, expires)] {
        assert!(source.send(
            now_ns(),
            Event {
                kind: Kind::DigitReceipt(true),
                token,
                expires: deadline
            }
        ));
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert!(signals.receive(now_ns()).is_none());
    }
    assert!(signals.digit(now_ns(), b'8', expires).is_none());
    tx.abort();
    rx.abort();
    let _ = tx.await;
    let _ = rx.await;
    assert!(signals.receive(now_ns()).is_none());
}

#[tokio::test]
async fn outbound_selection_requires_the_separate_verified_role_and_no_credential() {
    let dial = Gateway::systemd_dial();
    assert_eq!(dial.path, PathBuf::from("/run/rpt-advanced-asl-dial.sock"));
    assert_eq!((dial.uid, dial.pid), (0, 1));
    assert!(dial.dial_only);
    assert_eq!(
        select(dial, true).await.err().unwrap().kind(),
        ErrorKind::InvalidInput
    );
    for (outbound, role) in [(true, false), (false, true), (true, true)] {
        let (server, mut owner) = fixture();
        owner.dial_only = outbound;
        let station = owner.station;
        let task = tokio::spawn(async move {
            let worker = Uuid::new_v4();
            let mut hello = json!({"worker":worker});
            if role {
                hello["role"] = json!("dial");
            }
            let mut control = server.hello(hello).await;
            if role != outbound {
                assert!(control.receive().await.is_err());
                return;
            }
            let request = control.receive().await.unwrap();
            assert_eq!(request["op"], "prepare_dial");
            let grant = &request["grant"];
            assert_eq!(grant["station"], json!(station));
            assert_eq!(
                request["account"],
                json!({"node":716701,"port":4569,"codecs":["ulaw","opus"]})
            );
            control
                .send(&json!({"state":"prepared","grant":grant}))
                .await
                .unwrap();
            command(&mut control, "withdraw", grant).await;
            control
                .send(&json!({"state":"withdrawn","grant":grant}))
                .await
                .unwrap();
        });
        let result = select(owner, false).await;
        if outbound == role {
            assert!(result.unwrap().withdraw().await.unwrap().dial_only);
        } else {
            assert!(result.is_err());
        }
        task.await.unwrap();
    }
}

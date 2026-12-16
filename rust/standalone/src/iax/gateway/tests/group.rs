use super::*;
use rptadv_gateway_pcm::now_ns;
use std::{num::NonZeroU64, sync::Arc};

fn order() -> ListenerAccount {
    ListenerAccount {
        authority: selected(4569),
        jitter_ms: [20, 40, 100],
        codecs: [
            ("".into(), Arc::from(["ulaw".to_string()])),
            (
                "716799".into(),
                Arc::from(["opus".to_string(), "ulaw".to_string()]),
            ),
        ]
        .into(),
    }
}

fn update(ticket: u64, basis: u64) -> Selection {
    Selection::new(
        NonZeroU64::new(ticket).unwrap(),
        NonZeroU64::new(basis),
        [order()],
    )
    .unwrap()
}

async fn group_peer(socket: Socket, station: Uuid) -> (Channel<LIMIT>, Value) {
    let worker = Uuid::new_v4();
    let mut control = socket.hello(json!({"worker":worker})).await;
    let msg = control.receive().await.unwrap();
    let listener: Uuid = serde_json::from_value(msg["grant"]["listener_id"].clone()).unwrap();
    let request: Uuid = serde_json::from_value(msg["grant"]["request_id"].clone()).unwrap();
    assert!(!listener.is_nil() && !request.is_nil());
    let grant =
        json!({"station":station,"worker":worker,"request_id":request,"listener_id":listener});
    assert_eq!(msg, json!({"op":"prepare_group","grant":grant}));
    control
        .send(&json!({"grant":grant,"state":"prepared"}))
        .await
        .unwrap();
    command(&mut control, "activate", &grant).await;
    control
        .send(&json!({"grant":grant,"state":"active","registration":"off"}))
        .await
        .unwrap();
    (control, grant)
}

async fn step(
    control: &mut Channel<LIMIT>,
    grant: &Value,
    phase: &str,
    ticket: u64,
    basis: u64,
    state: &str,
) {
    let mut change = json!({"ticket":ticket,"phase":phase});
    if phase == "apply" {
        change["basis"] = json!(basis);
        change["rows"] = json!({(Uuid::from_bytes([1;16]).to_string()): {
            "account_id":Uuid::from_bytes([2;16]),"generation":52,"node":716701,"port":4569,
            "codecs":{"":["ulaw"],"716799":["opus","ulaw"]},"jitter_ms":[20,40,100]
        }});
    }
    assert_eq!(
        control.receive().await.unwrap(),
        json!({"grant":grant,"op":{"transition":change}})
    );
    let ticket = if state == "stale" { ticket + 1 } else { ticket };
    control
        .send(
            &json!({"grant":grant,"ticket":ticket,"state":if state=="stale"{"applied"}else{state}}),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn only_a_named_fresh_group_can_change_listener_membership() {
    let mut row = order();
    row.codecs
        .insert(String::new(), Arc::from(["a".repeat(8192)]));
    assert!(Selection::new(NonZeroU64::MIN, None, [row]).is_err());
    assert!(Selection::new(NonZeroU64::MIN, None, [order(), order()]).is_err());
    assert!(Gateway::systemd_dial().group().await.is_err());
    let (socket, owner) = fixture();
    let server = tokio::spawn(async move {
        let mut control = socket.hello(json!({"worker":Uuid::new_v4()})).await;
        assert!(control.receive().await.is_err());
    });
    assert!(
        owner
            .prepare(selected(4569), &["a".repeat(8192)], None)
            .await
            .is_err()
    );
    server.await.unwrap();
    for mode in [
        "stale",
        "release",
        "stale-caller",
        "reversed",
        "denied",
        "wrong-answer",
        "pending",
        "basis",
        "refusal",
    ] {
        let (socket, owner) = fixture();
        let station = owner.station;
        let worker = tokio::spawn(async move {
            let (mut control, grant) = group_peer(socket, station).await;
            if mode == "basis" {
                assert!(control.receive().await.is_err());
                return;
            }
            step(
                &mut control,
                &grant,
                "apply",
                1,
                0,
                if mode == "stale" { "stale" } else { "applied" },
            )
            .await;
            if mode == "refusal" {
                step(&mut control, &grant, "publish", 1, 0, "refused").await;
            }
            if matches!(mode, "stale" | "pending" | "refusal") {
                assert!(control.receive().await.is_err());
                return;
            }
            step(&mut control, &grant, "publish", 1, 0, "published").await;
            step(&mut control, &grant, "finish", 1, 0, "finished").await;
            step(&mut control, &grant, "apply", 2, 1, "refused").await;
            step(&mut control, &grant, "reverse", 2, 0, "reversed").await;
            step(&mut control, &grant, "apply", 3, 1, "applied").await;
            step(&mut control, &grant, "publish", 3, 0, "published").await;
            step(&mut control, &grant, "reverse", 3, 0, "reversed").await;
            if mode != "reversed" {
                let next = control.receive().await.unwrap();
                let request = &next["op"]["listen"];
                assert!(request.get("jitter_ms").is_none());
                assert_eq!(request["ticket"], 1);
                let mut receipt = json!({"grant":grant,"endpoint":request["endpoint"],"sequence":1,"lease":"shared","ticket":1,"state":"listening"});
                control.send(&receipt).await.unwrap();
                let mut challenge = receipt.clone();
                challenge["state"] = json!("authorize");
                challenge["source"] = json!("127.0.0.1");
                challenge["remote"] = json!(if mode == "denied" { "716798" } else { "716799" });
                challenge["port_id"] = json!(Uuid::from_bytes(if mode == "stale-caller" {
                    [99; 16]
                } else {
                    [1; 16]
                }));
                control.send(&challenge).await.unwrap();
                if mode == "stale-caller" {
                    assert!(control.receive().await.is_err());
                    return;
                }
                challenge["state"] = json!(if mode == "denied" { "deny" } else { "allow" });
                assert_eq!(control.receive().await.unwrap(), challenge);
                if mode == "wrong-answer" {
                    receipt["state"] = json!("answered");
                    receipt["port_id"] = json!(Uuid::from_bytes([8; 16]));
                    receipt["events"] = json!("asl-v2");
                    receipt["origin_ns"] = json!(now_ns());
                    receipt["codec"] = json!("ulaw");
                    receipt["rate"] = json!(8000);
                    control.send(&receipt).await.unwrap();
                    assert!(control.receive().await.is_err());
                    return;
                }
                receipt["state"] = json!("refused");
                control.send(&receipt).await.unwrap();
            }
            command(&mut control, "withdraw", &grant).await;
            control
                .send(&json!({"grant":grant,"state":"withdrawn"}))
                .await
                .unwrap();
        });
        let listener = owner.group().await.unwrap();
        let result = listener.apply(update(1, u64::from(mode == "basis"))).await;
        if matches!(mode, "stale" | "basis") {
            assert!(result.is_err());
            worker.await.unwrap();
            continue;
        }
        let (listener, ok) = result.unwrap();
        assert!(ok);
        if mode == "pending" {
            assert!(listener.apply(update(2, 0)).await.is_err());
            worker.await.unwrap();
            continue;
        }
        if mode == "refusal" {
            assert!(listener.publish(NonZeroU64::MIN).await.is_err());
            worker.await.unwrap();
            continue;
        }
        let listener = listener
            .publish(NonZeroU64::MIN)
            .await
            .unwrap()
            .finish(NonZeroU64::MIN)
            .await
            .unwrap();
        let (listener, ok) = listener.apply(update(2, 1)).await.unwrap();
        assert!(!ok);
        let listener = listener.reverse(NonZeroU64::new(2).unwrap()).await.unwrap();
        let (listener, ok) = listener.apply(update(3, 1)).await.unwrap();
        assert!(ok);
        let mut listener = listener
            .publish(NonZeroU64::new(3).unwrap())
            .await
            .unwrap()
            .reverse(NonZeroU64::new(3).unwrap())
            .await
            .unwrap();
        if mode != "reversed" {
            let result = listener
                .listen(
                    [0; 3],
                    now_ns() + 4_000_000_000,
                    |local, caller| async move {
                        assert_eq!(local, selected(4569));
                        (caller.remote == "716799").then_some(())
                    },
                    |_| true,
                    |_, _| async { panic!("no descriptor was offered") },
                )
                .await;
            if matches!(mode, "stale-caller" | "wrong-answer") {
                assert!(result.is_err());
                worker.await.unwrap();
                continue;
            }
            listener = result.unwrap();
        }
        listener.withdraw().await.unwrap();
        worker.await.unwrap();
    }
}

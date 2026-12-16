use super::*;
use rptadv_gateway_pcm::{Grant, Worker, now_ns};

async fn server(socket: Socket, station: Uuid, downgrade: bool) {
    let (mut control, grant) = socket.request(station, false).await;
    control
        .send(&json!({"grant":grant,"state":"prepared"}))
        .await
        .unwrap();
    command(&mut control, "activate", &grant).await;
    let observed = json!({"grant":grant,"state":"active","registration":"off"});
    control.send(&observed).await.unwrap();
    let mut calls = Vec::new();
    for sequence in 1..=17 {
        let request = control.receive().await.unwrap();
        let body = &request["op"]["listen"];
        let endpoint: Uuid = serde_json::from_value(body["endpoint"].clone()).unwrap();
        assert_eq!(
            request,
            json!({"grant":grant,"op":{"listen":{
                "endpoint":endpoint,"sequence":sequence,"events":"asl-v2",
                "expires":body["expires"],"jitter_ms":[20,40,100],"lease":"shared"
            }}})
        );
        let mut receipt =
            json!({"grant":grant,"endpoint":endpoint,"sequence":sequence,"state":"listening"});
        if downgrade {
            control.send(&receipt).await.unwrap();
            assert!(control.receive().await.is_err());
            return;
        }
        receipt["lease"] = json!("shared");
        control.send(&receipt).await.unwrap();
        let mut challenge = receipt.clone();
        challenge["state"] = json!("authorize");
        challenge["source"] = json!("127.0.0.1");
        challenge["remote"] = json!((716800 + sequence).to_string());
        control.send(&challenge).await.unwrap();
        challenge["state"] = json!(if sequence == 2 { "deny" } else { "allow" });
        assert_eq!(control.receive().await.unwrap(), challenge);
        if sequence == 2 {
            receipt["state"] = json!("refused");
            control.send(&receipt).await.unwrap();
            continue;
        }
        receipt["state"] = json!("answered");
        receipt["codec"] = json!("ulaw");
        receipt["rate"] = json!(8000);
        receipt["origin_ns"] = json!(now_ns());
        receipt["events"] = json!("asl-v2");
        control.send(&receipt).await.unwrap();
        let attachment = Grant {
            station,
            worker: serde_json::from_value(grant["worker"].clone()).unwrap(),
            endpoint,
            generation: sequence,
            expires: u64::MAX,
            rate: 8000,
            downlink: 0,
            uplink: 0,
        };
        let fd = control.as_ref();
        let (mut worker, audio) = fd
            .async_io(tokio::io::Interest::READABLE, || {
                Worker::accept_offer(fd, attachment.clone())
            })
            .await
            .unwrap();
        let events = worker.events().unwrap();
        let spans = worker.scheduled_receiver().unwrap();
        receipt["state"] = json!("attached");
        control.send(&receipt).await.unwrap();
        calls.push((
            audio,
            events,
            spans,
            tokio::spawn(worker.run()),
            endpoint,
            sequence,
        ));
    }
    for (index, state) in [(0, "applied"), (15, "refused")] {
        let (_, _, _, _, endpoint, sequence) = &calls[index];
        let edit = json!({"endpoint":endpoint,"sequence":sequence,"id":1,"jitter_ms":[30,60,140]});
        assert_eq!(
            control.receive().await.unwrap(),
            json!({"grant":grant,"op":{"playout":edit}})
        );
        control
            .send(&json!({"grant":grant,"playout":edit,"state":state}))
            .await
            .unwrap();
    }
    for _ in 0..2 {
        command(&mut control, "observe", &grant).await;
        control.send(&observed).await.unwrap();
    }
    command(&mut control, "withdraw", &grant).await;
    control
        .send(&json!({"grant":grant,"state":"withdrawn"}))
        .await
        .unwrap();
    for (_, _, _, task, _, _) in calls {
        assert!(
            timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
    }
}

#[tokio::test]
async fn concurrent_listener_keeps_distinct_receipts_and_rejects_downgrade() {
    for mode in ["dial", "started", "legacy", "shared"] {
        let (socket, owner) = fixture();
        let task = tokio::spawn(server(socket, owner.station, mode == "legacy"));
        let mut active = select(owner, false)
            .await
            .unwrap()
            .activate()
            .await
            .unwrap();
        if matches!(mode, "dial" | "started") {
            active.session.owner.dial_only = mode == "dial";
            active.session.sequence = u64::from(mode == "started");
            assert!(active.shared().is_err());
            task.abort();
            continue;
        }
        let mut listener = active.shared().unwrap();
        assert_eq!(listener.registration(), None);
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let mut routes = Vec::new();
        let expires = now_ns() + 6_000_000_000;
        let poll = |listener: Listener, sequence: u64| {
            let send = tx.clone();
            listener.listen(
                [20, 40, 100],
                expires,
                move |local, caller| async move {
                    assert_eq!(local, selected(4569));
                    assert_eq!(caller.remote, (716800 + sequence).to_string());
                    if sequence == 2 {
                        std::future::pending().await
                    }
                    Some(sequence)
                },
                move |id| *id == sequence,
                move |proof, route| async move {
                    assert_eq!(proof, route.generation);
                    send.try_send(route).unwrap();
                    std::future::pending().await
                },
            )
        };
        if mode == "legacy" {
            assert!(poll(listener, 1).await.is_err());
            task.await.unwrap();
            continue;
        }
        let mut rx = rx;
        for sequence in 1..=17 {
            listener = poll(listener, sequence).await.unwrap();
            if sequence != 2 {
                routes.push(
                    timeout(Duration::from_secs(1), rx.recv())
                        .await
                        .unwrap()
                        .unwrap(),
                );
            }
        }
        assert_eq!(routes.len(), 16);
        let mut results = Vec::new();
        for i in [0, 15] {
            let route = &mut routes[i];
            assert!(route.audio.active(now_ns()));
            results.push(
                route
                    .playout
                    .as_mut()
                    .unwrap()
                    .request(playout::Delays::new(30, 60, 140).unwrap())
                    .unwrap(),
            );
        }
        listener = poll(listener, 18).await.unwrap();
        assert_eq!(results[0].applied(), Some(true));
        assert_eq!(results[1].applied(), Some(false));
        drop(routes.remove(0));
        tokio::time::sleep(Duration::from_millis(30)).await;
        listener = listener.observe().await.unwrap();
        listener.withdraw().await.unwrap();
        assert!(routes.iter().all(|route| !route.audio.active(now_ns())));
        task.await.unwrap();
    }
}

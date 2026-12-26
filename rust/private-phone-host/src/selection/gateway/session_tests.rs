//! Exercise the actual station IPC framing and native attachment negotiation.
//! No external account, registrar, media adapter or credentials are used.
use super::*;
use crate::gateway_pcm::{provider, tests::account};
use rptadv_gateway_pcm_sdk::{PcmGrant, Pump};
use std::{os::fd::AsFd, sync::Mutex};
use tokio::io::Interest;

fn dial() -> (Dial, Receiver<DialReply>) {
    let (result, reply) = mpsc::sync_channel(1);
    (
        Dial {
            progress: Arc::default(),
            cancel: Arc::default(),
            result,
        },
        reply,
    )
}

/// A real grant from one poll or dial, including its dedicated progress endpoint.
pub(super) async fn attach(
    peer: &mut Channel<LIMIT>,
    request: &Value,
    operation: &str,
    mut receipt: Value,
) -> (Pump, Audio) {
    let id = |value: &Value| {
        Uuid::parse_str(value.as_str().unwrap())
            .unwrap()
            .into_bytes()
    };
    let grant = PcmGrant {
        station: id(&request["grant"]["station"]),
        worker: id(&request["grant"]["worker"]),
        endpoint: id(&receipt["endpoint"]),
        generation: receipt["sequence"].as_u64().unwrap(),
        downlink: 0,
        uplink: 0,
        rate: 8000,
        expires: request["op"][operation]["expires"].as_u64().unwrap(),
    };
    peer.send(&receipt).await.unwrap();
    let sdk = provider().unwrap();
    let pair = peer
        .as_ref()
        .async_io(Interest::READABLE, || {
            sdk.accept_offer(peer.as_ref().as_fd(), &grant)
        })
        .await
        .unwrap();
    receipt["state"] = json!("attached");
    peer.send(&receipt).await.unwrap();
    pair
}

pub(super) fn response(request: &Value, operation: &str, state: &str) -> Value {
    let op = &request["op"][operation];
    json!({
        "grant":request["grant"],"state":state,
        "endpoint":op["endpoint"],"sequence":op["sequence"]
    })
}

pub(super) async fn provisional(peer: &mut Channel<LIMIT>, request: &Value) -> (Pump, Audio) {
    let mut receipt = response(request, "dial", "provisional");
    receipt["endpoint"] = request["op"]["dial"]["progress"].clone();
    attach(peer, request, "dial", receipt).await
}

#[tokio::test]
async fn incoming_answer_needs_capacity_and_the_exact_still_owned_decision() {
    for (full, wrong_call) in [(true, false), (false, true), (false, false)] {
        let (mut session, mut peer) = session_pair().await;
        if full {
            session.media.spawn(std::future::pending());
        }
        let held = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&held);
        let callback: Incoming = Arc::new(move |call| {
            assert!(!full);
            call.answer_permit().answer().unwrap();
            *slot.lock().unwrap() = Some(call);
        });
        let offer = async {
            let request = peer.receive().await.unwrap();
            let mut receipt = response(&request, "poll", "offered");
            receipt["source"] = json!("127.0.0.1:5060");
            receipt["digits"] = json!(0);
            receipt["call"] = json!(7);
            let _pair = attach(&mut peer, &request, "poll", receipt.clone()).await;
            let decision = peer.receive().await.unwrap();
            assert_eq!(decision["op"]["decision"]["accept"], !full);
            // Product may retire a call after deciding, before the final receipt.
            let call = held.lock().unwrap().take();
            assert_eq!(call.is_some(), !full);
            if let Some(call) = call {
                assert!(!call.established());
            }
            receipt["state"] = json!("answered");
            if wrong_call {
                receipt["call"] = json!(8);
            }
            peer.send(&receipt).await.unwrap();
        };
        let (result, ()) = timeout(EXCHANGE, async {
            tokio::join!(session.poll(&callback, 1), offer)
        })
        .await
        .unwrap();
        if full || wrong_call {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidData);
        } else {
            result.unwrap();
        }
        assert_eq!(session.media.len(), usize::from(full));
    }
}

#[tokio::test]
async fn single_dial_rejects_overlap_and_preserves_the_terminal_receipt() {
    let (mut session, mut peer) = session_pair().await;
    session.media.spawn(std::future::pending());
    let (target, reply) = dial();
    session.dial("742".into(), target, false).await.unwrap();
    assert!(matches!(
        reply.try_recv(),
        Ok(DialReply::Final(Err(Error::Retired)))
    ));
    assert_eq!(session.sequence, 0);
    session.media.shutdown().await;
    for ringing in [false, true] {
        let (target, reply) = dial();
        let progress = Arc::clone(&target.progress);
        // SAFETY: zero capacity is a status query with no PCM destination.
        let status = || unsafe { progress.copy(std::ptr::null_mut(), 0) };
        let gateway = async {
            let request = peer.receive().await.unwrap();
            let (mut pump, mut queue) = provisional(&mut peer, &request).await;
            if ringing {
                peer.send(&response(&request, "dial", "ringing"))
                    .await
                    .unwrap();
                while status().0 != 1 {
                    tokio::task::yield_now().await;
                }
                let now = now_ns();
                assert!(queue.publish(now, 0, now + 50_000_000, &[0.25; 160]));
                pump.turn(now).unwrap();
                // Original audio supersedes ringing before the final answer.
                while status().0 != 0 {
                    tokio::task::yield_now().await;
                }
            }
            let mut refusal = response(&request, "dial", "refused");
            refusal["status"] = json!(486);
            peer.send(&refusal).await.unwrap();
        };
        let (result, ()) = timeout(EXCHANGE, async {
            tokio::join!(session.dial("742".into(), target, false), gateway)
        })
        .await
        .unwrap();
        result.unwrap();
        assert_eq!(status(), (0, 486, 0, 0));
        assert!(matches!(
            reply.try_recv(),
            Ok(DialReply::Final(Err(Error::Retired)))
        ));
        assert!(session.pending.is_empty() && session.media.is_empty());
    }
}

#[tokio::test]
async fn cancelled_dial_stops_the_provisional_owner_before_awaiting_refusal() {
    let (mut session, mut peer) = session_pair().await;
    let (target, result) = dial();
    let cancel = Arc::clone(&target.cancel);
    let gateway = async {
        let request = peer.receive().await.unwrap();
        let (mut pump, _queue) = provisional(&mut peer, &request).await;
        cancel.store(true, Ordering::Release);
        // A cancelled local provisional pump closes this exact PCM attachment.
        loop {
            if let Err(error) = pump.turn(now_ns()) {
                assert_eq!(error.kind(), ErrorKind::ConnectionAborted);
                break;
            }
            tokio::task::yield_now().await;
        }
        peer.send(&response(&request, "dial", "refused"))
            .await
            .unwrap();
    };
    let (outcome, ()) = timeout(EXCHANGE, async {
        tokio::join!(session.dial("742".into(), target, false), gateway)
    })
    .await
    .unwrap();
    outcome.unwrap();
    assert!(matches!(
        result.try_recv(),
        Ok(DialReply::Final(Err(Error::Retired)))
    ));
}

#[tokio::test]
async fn advance_refuses_misbound_duplicate_and_cancelled_progress() {
    for (cancelled, duplicate) in [(true, false), (false, true), (false, false)] {
        let (mut session, mut peer) = session_pair().await;
        let (target, result) = dial();
        let cancel = Arc::clone(&target.cancel);
        let gateway = async {
            let request = peer.receive().await.unwrap();
            let _pair = provisional(&mut peer, &request).await;
            let mut reply = response(&request, "dial", "ringing");
            if duplicate {
                let first = peer.receive().await.unwrap();
                assert_eq!(first["op"]["advance"]["cancel"], false);
                peer.send(&reply).await.unwrap();
            }
            let advance = peer.receive().await.unwrap();
            assert_eq!(advance["op"]["advance"]["cancel"], cancelled);
            if !cancelled && !duplicate {
                reply["sequence"] = json!(0);
            }
            peer.send(&reply).await.unwrap();
        };
        let owner = async {
            session.dial("742".into(), target, true).await.unwrap();
            cancel.store(cancelled, Ordering::Release);
            if duplicate {
                session.advance().await.unwrap();
            }
            assert_eq!(
                session.advance().await.unwrap_err().kind(),
                ErrorKind::InvalidData
            );
        };
        timeout(EXCHANGE, async { tokio::join!(owner, gateway) })
            .await
            .unwrap();
        assert!(matches!(result.try_recv(), Err(TryRecvError::Disconnected)));
        assert!(session.pending.is_empty() && session.media.is_empty());
    }
}

#[tokio::test]
async fn the_endpoint_and_the_attach_receipt_must_both_match() {
    for wrong_endpoint in [true, false] {
        let (mut session, mut peer) = session_pair().await;
        let (target, reply) = dial();
        let gateway = async {
            let request = peer.receive().await.unwrap();
            let mut receipt = response(&request, "dial", "provisional");
            if !wrong_endpoint {
                receipt["endpoint"] = request["op"]["dial"]["progress"].clone();
            }
            peer.send(&receipt).await.unwrap();
            if !wrong_endpoint {
                // Repeating the provisional reply is not attachment confirmation.
                peer.send(&receipt).await.unwrap();
            }
        };
        let (outcome, ()) = timeout(EXCHANGE, async {
            tokio::join!(session.dial("742".into(), target, false), gateway)
        })
        .await
        .unwrap();
        assert_eq!(outcome.unwrap_err().kind(), ErrorKind::InvalidData);
        assert!(matches!(reply.try_recv(), Err(TryRecvError::Disconnected)));
        assert!(session.pending.is_empty() && session.media.is_empty());
    }
}

#[tokio::test]
async fn iax_cannot_claim_sip_digit_capabilities_or_reverse_a_sip_registration_rejection() {
    let (mut session, mut peer) = session_pair().await;
    session.row = Arc::new(account(1, Protocol::Iax2));
    let mut answer = json!({
        "state":"answered","call":1,"source":"127.0.0.1:4569","digits":64
    });
    let dialog = |answer: &Value| session.dialog(&mut json!({}), answer, "answered");
    assert_eq!(dialog(&answer).unwrap_err().kind(), ErrorKind::InvalidData);
    answer["digits"] = json!(0);
    assert_eq!(dialog(&answer).unwrap().1, 0);
    let trial = Trial::Bidirectional(Arc::new(drop));
    peer.send(&json!({"grant":session.grant,"state":"registration_rejected"}))
        .await
        .unwrap();
    assert!(matches!(
        session.register(&trial).await,
        Err(error) if error.kind() == ErrorKind::InvalidData
    ));
    assert_eq!(peer.receive().await.unwrap()["account"]["protocol"], "iax2");
}

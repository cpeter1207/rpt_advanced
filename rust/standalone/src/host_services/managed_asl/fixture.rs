//! Synthetic wire peer for the real isolated Standalone grouped owner.
use super::*;
use gateway_pcm::{PcmGrant, Sdk};
use rptadv_station_ipc::{Channel, service_uid};
use serde_json::{Value, json};
use std::{io, os::fd::AsFd, path::PathBuf, sync::mpsc};
use tokio::sync::oneshot;
use uuid::Uuid;

type Pipe = Channel<8192>;
pub(super) const STATION: Uuid = Uuid::from_bytes([41; 16]);
pub(super) fn sdk() -> Sdk {
    crate::gateway_pcm_test_sdk()
}
pub(super) fn config() -> GroupConfig {
    GroupConfig::new(STATION, sdk())
}

#[derive(Clone, Copy)]
pub(super) enum Attachment {
    Accept,
    RefuseText,
    CloseBeforeAttachReceipt,
    RefuseBeforeMedia,
    MediaOfferResourceFailure,
    DropListener,
    StaleReceipt,
}
pub(super) struct Offer {
    pub(super) port: Uuid,
    pub(super) attachment: Attachment,
}
pub(super) struct Fixture {
    path: PathBuf,
    backlog: std::os::unix::net::UnixListener,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<io::Result<()>>>,
    refuse_attempt: Arc<std::sync::atomic::AtomicU64>,
    drop_attempt: Arc<std::sync::atomic::AtomicU64>,
    pub(super) offers: mpsc::SyncSender<Offer>,
    pub(super) observed: mpsc::Receiver<Value>,
}

impl Fixture {
    pub(super) fn start() -> Self {
        let path =
            std::env::temp_dir().join(format!("rpt-fixture-{}.sock", Uuid::new_v4().simple()));
        let socket = std::os::unix::net::UnixListener::bind(&path).unwrap();
        socket.set_nonblocking(true).unwrap();
        let backlog = socket.try_clone().unwrap();
        let (stop, closed) = oneshot::channel();
        let (offers, pending) = mpsc::sync_channel(8);
        let (witness, observed) = mpsc::channel();
        let refuse_attempt = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let refusal = refuse_attempt.clone();
        let drop_attempt = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let dropped = drop_attempt.clone();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(async {
                let socket = tokio::net::UnixListener::from_std(socket)?;
                tokio::select! {
                    biased;
                    _ = closed => Ok(()),
                    result = async {
                        let mut previous = None;
                        loop {
                            let (stream, _) = socket.accept().await?;
                            let pipe = Pipe::negotiate(stream, service_uid()).await?;
                            previous = worker(pipe, &pending, &witness, &refusal, &dropped, previous).await?;
                            if previous.is_none() {
                                return Ok(());
                            }
                        }
                    } => result,
                }
            })
        });
        Self {
            path,
            backlog,
            stop: Some(stop),
            thread: Some(thread),
            refuse_attempt,
            drop_attempt,
            offers,
            observed,
        }
    }

    /// Check the queue after the sole owner has joined and the last worker withdrew.
    pub(super) fn assert_no_reconnect(&self) {
        assert_eq!(
            self.backlog.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    pub(super) fn drop_apply(&self, attempt: u64) {
        self.drop_attempt
            .store(attempt, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn refuse_apply(&self, attempt: u64) {
        self.refuse_attempt
            .store(attempt, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn observed_transition(&self, phase: &str, ticket: u64) -> bool {
        self.observed.try_iter().any(|request| {
            let step = &request["op"]["transition"];
            step["phase"] == phase && step["ticket"] == ticket
        })
    }

    pub(super) fn endpoint(&self) -> (PathBuf, u32, i32) {
        (
            self.path.clone(),
            service_uid(),
            i32::try_from(std::process::id()).unwrap(),
        )
    }

    pub(super) fn install(&self, host: &mut HostServicesOwner) {
        let mut cfg = config();
        cfg.endpoint = Some(self.endpoint());
        host.install_grouped_asl(cfg).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap().unwrap();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn worker(
    mut pipe: Pipe,
    pending: &mpsc::Receiver<Offer>,
    witness: &mpsc::Sender<Value>,
    refusal: &std::sync::atomic::AtomicU64,
    dropped: &std::sync::atomic::AtomicU64,
    previous: Option<Value>,
) -> io::Result<Option<Value>> {
    let worker = Uuid::new_v4();
    pipe.send(&json!({"worker":worker})).await?;
    let prepare = pipe.receive().await?;
    let grant = prepare["grant"].clone();
    assert_eq!(grant["station"], json!(STATION));
    assert_eq!(grant["worker"], json!(worker));
    assert_eq!(prepare["op"], "prepare_group");
    pipe.send(&json!({"grant":grant,"state":"prepared"}))
        .await?;
    assert_eq!(
        pipe.receive().await?,
        json!({"grant":grant,"op":"activate"})
    );
    pipe.send(&json!({"grant":grant,"state":"active","registration":"off"}))
        .await?;
    let sdk = sdk();
    let mut calls = tokio::task::JoinSet::new();
    loop {
        let request = pipe.receive().await?;
        assert_eq!(request["grant"], grant);
        let op = &request["op"];
        if let Some(step) = op.get("transition") {
            let phase = step["phase"].as_str().unwrap();
            if phase == "apply"
                && step["ticket"].as_u64()
                    == Some(dropped.load(std::sync::atomic::Ordering::Acquire))
            {
                return Ok(None);
            }
            let state = match phase {
                "apply"
                    if step["ticket"].as_u64()
                        == Some(refusal.load(std::sync::atomic::Ordering::Acquire)) =>
                {
                    "refused"
                }
                "apply" => "applied",
                "publish" => "published",
                "reverse" => "reversed",
                "finish" => "finished",
                _ => panic!("illegal grouped phase: {phase}"),
            };
            let _ = witness.send(request.clone());
            pipe.send(&json!({"grant":grant,"state":state,"ticket":step["ticket"]}))
                .await?;
        } else if let Some(listen) = op.get("listen") {
            let mut receipt = json!({"grant":grant,"endpoint":listen["endpoint"],"sequence":listen["sequence"],
                "ticket":listen["ticket"],"lease":"shared","state":"refused"});
            let Ok(plan) = pending.try_recv() else {
                pipe.send(&receipt).await?;
                continue;
            };
            assert_eq!(listen["text"], "asl-radio-ingress-v1");
            assert_eq!(listen["events"], "asl-v2");
            if matches!(plan.attachment, Attachment::DropListener) {
                return Ok(Some(grant));
            }
            if matches!(plan.attachment, Attachment::StaleReceipt) {
                // All fields except the obsolete group grant describe this exact listen.
                receipt["grant"] = previous.expect("retired worker grant");
                pipe.send(&receipt).await?;
                let closed = matches!(pipe.receive_frame().await, Ok(None));
                let _ = witness.send(json!({"stale_channel_closed":closed}));
                return Ok(Some(grant));
            }
            let mut listening = receipt.clone();
            listening["state"] = json!("listening");
            pipe.send(&listening).await?;
            let mut question = listening;
            question["state"] = json!("authorize");
            question["port_id"] = json!(plan.port);
            question["remote"] = json!("716701");
            question["source"] = json!("127.0.0.1");
            pipe.send(&question).await?;
            let decision = pipe.receive().await?;
            let _ = witness.send(decision.clone());
            if decision["state"] == "deny" {
                question["state"] = json!("deny");
                assert_eq!(question, decision);
                pipe.send(&receipt).await?;
                continue;
            }
            question["state"] = json!("allow");
            assert_eq!(question, decision);
            if matches!(plan.attachment, Attachment::RefuseBeforeMedia) {
                pipe.send(&receipt).await?;
                continue;
            }
            let mut answer = receipt.clone();
            answer["state"] = json!("answered");
            answer["port_id"] = json!(plan.port);
            answer["codec"] = json!("ulaw");
            answer["rate"] = json!(8000);
            answer["origin_ns"] = json!(sdk.now_ns());
            answer["events"] = json!("asl-v2");
            answer["text"] = json!("asl-radio-ingress-v1");
            pipe.send(&answer).await?;
            if matches!(plan.attachment, Attachment::MediaOfferResourceFailure) {
                // No allocation can succeed in the bounded test child. The
                // parent must retire the receiver before publishing any media.
                let closed = matches!(pipe.receive_frame().await, Ok(None));
                let _ = witness.send(json!({"allocation_failure_parent_closed":closed}));
                return Ok(None);
            }
            let endpoint = serde_json::from_value::<Uuid>(listen["endpoint"].clone()).unwrap();
            let lease = PcmGrant {
                station: *STATION.as_bytes(),
                worker: *worker.as_bytes(),
                endpoint: *endpoint.as_bytes(),
                generation: listen["sequence"].as_u64().unwrap(),
                downlink: 0,
                uplink: 0,
                expires: u64::MAX,
                rate: 8000,
            };
            let (pump, audio) = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    pipe.as_ref().readable().await?;
                    match sdk.accept_offer(pipe.as_ref().as_fd(), &lease) {
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            tokio::task::yield_now().await
                        }
                        outcome => break outcome,
                    }
                }
            })
            .await??;
            let text = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    pipe.as_ref().readable().await?;
                    match Pipe::accept_child_stream(pipe.as_ref(), b'T') {
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            tokio::task::yield_now().await
                        }
                        outcome => break outcome,
                    }
                }
            })
            .await??;
            if matches!(plan.attachment, Attachment::CloseBeforeAttachReceipt) {
                return Ok(Some(grant));
            }
            if matches!(plan.attachment, Attachment::RefuseText) {
                pipe.send(&receipt).await?;
                continue;
            }
            receipt = answer;
            receipt["state"] = json!("attached");
            pipe.send(&receipt).await?;
            let grant = grant.clone();
            let sequence = lease.generation;
            let clock = sdk.clone();
            calls.spawn(maintain(
                pump, audio, text, grant, endpoint, sequence, clock,
            ));
            let _ = witness.send(receipt);
        } else if let Some(edited) = op.get("playout") {
            let _ = witness.send(request.clone());
            pipe.send(&json!({"grant":grant,"playout":edited,"state":"applied"}))
                .await?;
        } else if op == "withdraw" {
            pipe.send(&json!({"grant":grant,"state":"withdrawn"}))
                .await?;
            let _ = witness.send(request);
            return Ok(None);
        } else if op == "observe" {
            pipe.send(&json!({"grant":grant,"state":"active","registration":"off"}))
                .await?;
        } else {
            panic!("unrecognized grouped fixture operation {op}");
        }
        while calls.try_join_next().is_some() {}
    }
}

async fn maintain(
    pump: gateway_pcm::Pump,
    _audio: gateway_pcm::Audio,
    mut text: Pipe,
    grant: Value,
    endpoint: Uuid,
    sequence: u64,
    sdk: Sdk,
) {
    let relay = async {
        loop {
            let Ok(request) = text.receive().await else {
                break;
            };
            assert_eq!(request["grant"], grant);
            let command = &request["op"]["text"];
            assert_eq!(command["endpoint"], json!(endpoint));
            assert_eq!(command["sequence"], sequence);
            let reply =
                json!({"grant":grant,"state":"text","endpoint":endpoint,"sequence":sequence});
            if text.send(&reply).await.is_err() {
                break;
            }
        }
    };
    tokio::select! { _=crate::iax::gateway_outbound::run_pcm(pump,&sdk,||false)=>{}, ()=relay=>{} }
}

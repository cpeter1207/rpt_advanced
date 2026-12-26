//! Bounded supervisors for the existing synchronous, non-audio Product call.
use super::{Authority, Dial, Media, SETUP, Sdk, Uuid, dial};
use crate::iax::playout::PlayoutControl;
use std::{
    io::{self, ErrorKind},
    net::SocketAddr,
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

const LIMIT: usize = 16;
const PROOF_TIMEOUT: Duration = Duration::from_millis(500);

pub(crate) struct Outbound {
    sdk: Sdk,
    station: Uuid,
    jobs: Mutex<Vec<Job>>,
    #[cfg(test)]
    target: Option<(std::path::PathBuf, u32, i32)>,
}

struct Job {
    stop: oneshot::Sender<()>,
    thread: JoinHandle<()>,
}

pub(crate) struct Ready {
    pub(crate) media: Media,
    pub(crate) control: PlayoutControl,
    pub(crate) stop: oneshot::Sender<()>,
}

enum Reply {
    Check(mpsc::SyncSender<()>),
    Ready(Box<Ready>),
}

impl Outbound {
    #[cfg(test)]
    /// Select the explicitly isolated local dial-worker fixture for this test owner.
    pub(crate) fn use_test_target(&mut self, target: (std::path::PathBuf, u32, i32)) {
        self.target = Some(target);
    }

    /// A single sole provider for this controller process incarnation.
    pub(crate) fn new(sdk: Sdk, station: Uuid) -> io::Result<Self> {
        if station.is_nil() {
            return Err(ErrorKind::InvalidInput.into());
        }
        sdk.require_worker()?;
        Ok(Self {
            sdk,
            station,
            jobs: Mutex::new(Vec::new()),
            #[cfg(test)]
            target: None,
        })
    }

    pub(crate) fn sdk(&self) -> &Sdk {
        &self.sdk
    }

    /// The current callback and its opaque Product context stay on this
    /// calling thread. Confirm each worker challenge and the final publication.
    pub(crate) fn originate(
        &self,
        authority: Authority,
        destination: &str,
        address: SocketAddr,
        jitter_ms: [u32; 3],
        codecs: Arc<[String]>,
        mut current: impl FnMut() -> bool,
    ) -> Option<Ready> {
        let started = Instant::now();
        if !current() {
            return None;
        }
        let (reply, receive) = mpsc::sync_channel(1);
        let mut jobs = self.jobs.lock().ok()?;
        for finished in jobs.extract_if(.., |job| job.thread.is_finished()) {
            let _ = finished.thread.join();
        }
        if jobs.len() >= LIMIT {
            return None;
        }
        let (stop, shutdown) = oneshot::channel();
        let remote = destination.to_owned();
        let sdk = self.sdk.clone();
        let station = self.station;
        #[cfg(test)]
        let target = self.target.clone();
        let expires = sdk.now_ns().saturating_add(SETUP.as_nanos() as u64);
        let thread = std::thread::Builder::new()
            .name("rpt-asl-dial".into())
            .spawn(move || {
                if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    runtime.block_on(async {
                        let call = Dial {
                            authority,
                            station,
                            destination: &remote,
                            address,
                            expires,
                            jitter_ms,
                            codecs: &codecs,
                        };
                        establish(
                            &sdk,
                            call,
                            reply,
                            shutdown,
                            #[cfg(test)]
                            target,
                        )
                        .await;
                    });
                }
            })
            .ok()?;
        jobs.push(Job { stop, thread });
        drop(jobs);
        await_route(receive, started, current)
    }
}

impl Drop for Outbound {
    fn drop(&mut self) {
        let jobs = self
            .jobs
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        let threads = jobs
            .drain(..)
            .map(|job| {
                let _ = job.stop.send(());
                job.thread
            })
            .collect::<Vec<_>>();
        for thread in threads {
            let _ = thread.join();
        }
    }
}

fn await_route(
    receive: mpsc::Receiver<Reply>,
    started: Instant,
    mut current: impl FnMut() -> bool,
) -> Option<Ready> {
    loop {
        let reply = receive
            .recv_timeout(SETUP.checked_sub(started.elapsed())?)
            .ok()?;
        if !current() {
            return None;
        }
        match reply {
            Reply::Check(resume) => resume.try_send(()).ok()?,
            Reply::Ready(route) => return Some(*route),
        }
    }
}

fn request_current(reply: &mpsc::SyncSender<Reply>) -> bool {
    let (resume, ack) = mpsc::sync_channel(1);
    reply.try_send(Reply::Check(resume)).is_ok() && ack.recv_timeout(PROOF_TIMEOUT).is_ok()
}

async fn establish(
    sdk: &Sdk,
    call: Dial<'_>,
    reply: mpsc::SyncSender<Reply>,
    mut shutdown: oneshot::Receiver<()>,
    #[cfg(test)] target: Option<(std::path::PathBuf, u32, i32)>,
) {
    let prepare = async {
        #[cfg(test)]
        if let Some((path, uid, pid)) = target {
            let stream = tokio::net::UnixStream::connect(path).await?;
            return super::on_stream(sdk, stream, uid, pid, call, || request_current(&reply)).await;
        }
        dial(sdk, call, || request_current(&reply)).await
    };
    let result = tokio::select! {
        biased;
        _ = &mut shutdown => return,
        result = prepare => result,
    };
    let Ok(Some((mut owner, media))) = result else {
        return;
    };
    let control = owner
        .connect_playout()
        .expect("fresh dial owner has no playout receiver");
    let (stop, retire) = oneshot::channel();
    let _ = reply.try_send(Reply::Ready(Box::new(Ready {
        media,
        control,
        stop,
    })));
    drop(reply);
    // If publication failed or Product rejected its final proof, Ready's
    // sender is dropped and this exact lease still gets confirmed withdrawal.
    let _ = owner
        .supervise(sdk, async move {
            tokio::select! { _ = &mut shutdown => {}, _ = retire => {} }
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::{NonZeroU16, NonZeroU64};

    #[test]
    fn verified_manager_publication_carries_one_leg_and_drop_withdraws_it() {
        use super::super::{
            EXCHANGE, Pipe,
            tests::{prepare, sdk},
        };
        use gateway_pcm::PcmGrant;
        use rptadv_station_ipc::service_uid;
        use serde_json::json;
        use std::os::{fd::AsFd, unix::net::UnixListener};
        use tokio::time::timeout;

        let sdk = sdk();
        let station = Uuid::from_bytes([3; 16]);
        let mut owner = super::super::Outbound::new(sdk.clone(), station).unwrap();
        let socket = std::env::temp_dir().join(format!("rpt-asl-fixture-{}.sock", Uuid::new_v4()));
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let uid = service_uid();
        owner.target = Some((
            socket.clone(),
            uid,
            i32::try_from(std::process::id()).unwrap(),
        ));
        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::new(7).unwrap(),
            wire: NonZeroU64::new(716701).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
        };
        let clock = sdk.clone();
        let server = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let listener=tokio::net::UnixListener::from_std(listener).unwrap();
                let (stream,_)=timeout(EXCHANGE,listener.accept()).await.unwrap().unwrap();
                let (mut pipe,grant,worker,leg)=prepare(stream,uid,None).await;
                let origin_ns=clock.now_ns();
                let mut answer=json!({"grant":grant,"endpoint":leg,"sequence":1,"state":"answered","codec":"ulaw",
                    "rate":8000,"origin_ns":origin_ns,"events":"asl-v2","text":"asl-radio-ingress-v1","lease":"supervised"});
                pipe.send(&answer).await.unwrap();
                let attachment=PcmGrant { station:*station.as_bytes(),worker:*worker.as_bytes(),endpoint:*leg.as_bytes(),
                    generation:1,downlink:0,uplink:0,expires:u64::MAX,rate:8000 };
                let (_pump,_audio)=timeout(EXCHANGE,async {
                    loop {
                        pipe.as_ref().readable().await.unwrap();
                        match clock.accept_offer(pipe.as_ref().as_fd(),&attachment) {
                            Err(e) if e.kind()==ErrorKind::WouldBlock=>tokio::task::yield_now().await,
                            result=>break result.unwrap(),
                        }
                    }
                }).await.unwrap();
                let mut child=timeout(EXCHANGE,async {
                    loop {
                        pipe.as_ref().readable().await.unwrap();
                        match Pipe::accept_child_stream(pipe.as_ref(),b'T') {
                            Err(e) if e.kind()==ErrorKind::WouldBlock=>tokio::task::yield_now().await,
                            result=>break result.unwrap(),
                        }
                    }
                }).await.unwrap();
                assert!(timeout(Duration::from_millis(3),child.as_ref().readable()).await.is_err());
                answer["state"]=json!("attached");
                pipe.send(&answer).await.unwrap();
                let text=async {
                    loop {
                        let request=child.receive().await.unwrap();
                        let mut response=json!({"grant":grant,"endpoint":leg,"sequence":1,"state":"text"});
                        if let Some(send)=request["op"]["text"].get("send") {
                            assert_eq!(send["bytes_b64"],"IU5FV0tFWTEh");
                            response["sent"]=json!({"token":send["token"],"accepted":true});
                        }
                        child.send(&response).await.unwrap();
                    }
                };
                let control=async {
                    let playout=json!({"endpoint":leg,"sequence":1,"id":1,"jitter_ms":[20,40,80]});
                    assert_eq!(pipe.receive().await.unwrap(),json!({"grant":grant,"op":{"playout":playout}}));
                    pipe.send(&json!({"grant":grant,"state":"applied","playout":playout})).await.unwrap();
                    assert_eq!(pipe.receive().await.unwrap(),json!({"grant":grant,"op":"withdraw"}));
                    pipe.send(&json!({"grant":grant,"state":"withdrawn"})).await.unwrap();
                };
                timeout(EXCHANGE,async { tokio::select! { biased; ()=control=>{}, ()=text=>panic!("unexpected text completion"), } }).await.unwrap();
            });
        });
        let caller = std::thread::current().id();
        let mut proofs = 0;
        let super::super::LeaseMedia {
            media,
            mut control,
            stop,
        } = owner
            .originate(
                authority,
                "716799",
                "127.0.0.1:54231".parse().unwrap(),
                [20, 40, 100],
                Arc::from(["ulaw".into()]),
                || {
                    assert_eq!(std::thread::current().id(), caller);
                    proofs += 1;
                    true
                },
            )
            .unwrap();
        assert!(proofs >= 5);
        assert_eq!(media.codec, "ulaw");
        assert!(media.audio.active(owner.sdk().now_ns()));
        assert!(media.text.send(sdk.now_ns(), b"!NEWKEY1!"));
        let requested = control
            .request(crate::iax::playout::Delays::new(20, 40, 80).unwrap())
            .unwrap();
        let deadline = Instant::now() + EXCHANGE;
        while requested.applied().is_none() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(requested.applied(), Some(true));
        drop(stop);
        server.join().unwrap();
        drop(owner);
        std::fs::remove_file(socket).unwrap();
    }

    #[test]
    fn proof_bounces_on_product_caller_and_never_resumes_a_stale_challenge() {
        let thread = std::thread::current().id();
        let (send, read) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            assert!(request_current(&send));
            assert!(!request_current(&send));
        });
        let mut count = 0;
        assert!(
            await_route(read, Instant::now(), || {
                assert_eq!(std::thread::current().id(), thread);
                count += 1;
                count == 1
            })
            .is_none()
        );
        assert_eq!(count, 2);
        worker.join().unwrap();
    }

    #[test]
    fn dial_manager_reaps_finished_owner_and_never_starts_a_retired_request() {
        let sdk = super::super::tests::sdk();
        let mut owner = super::super::Outbound::new(sdk, Uuid::from_bytes([1; 16])).unwrap();
        let absent = std::env::temp_dir().join(format!("asl-missing-dial-{}.sock", Uuid::new_v4()));
        owner.target = Some((
            absent,
            rptadv_station_ipc::service_uid(),
            std::process::id().try_into().unwrap(),
        ));
        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::MIN,
            wire: NonZeroU64::MIN,
            port: NonZeroU16::MIN,
        };
        let originate = |current| {
            owner.originate(
                authority,
                "716799",
                "127.0.0.1:4569".parse().unwrap(),
                [20, 40, 100],
                Arc::from(["ulaw".to_owned()]),
                || current,
            )
        };
        assert!(originate(false).is_none());
        assert!(owner.jobs.lock().unwrap().is_empty());
        let (stop, _signal) = oneshot::channel();
        let thread = std::thread::spawn(|| {});
        let deadline = Instant::now() + Duration::from_secs(1);
        while !thread.is_finished() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        owner.jobs.lock().unwrap().push(Job { stop, thread });
        assert!(originate(true).is_none());
        assert_eq!(owner.jobs.lock().unwrap().len(), 1);
        let (send, _read) = mpsc::sync_channel(1);
        let (resume, _ack) = mpsc::sync_channel(1);
        assert!(send.try_send(Reply::Check(resume)).is_ok());
        assert!(!request_current(&send));
    }

    #[test]
    fn no_attempt_starts_when_all_supervisors_are_retained() {
        let sdk = super::super::tests::sdk();
        let owner = super::super::Outbound::new(sdk, Uuid::from_bytes([1; 16])).unwrap();
        assert!(owner.sdk().now_ns() > 0);
        for _ in 0..LIMIT {
            let (stop, stop_signal) = oneshot::channel();
            let thread = std::thread::spawn(move || {
                let _ = stop_signal.blocking_recv();
            });
            owner.jobs.lock().unwrap().push(Job { stop, thread });
        }
        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::MIN,
            wire: NonZeroU64::MIN,
            port: NonZeroU16::MIN,
        };
        let mut checks = 0;
        assert!(
            owner
                .originate(
                    authority,
                    "716799",
                    "127.0.0.1:4569".parse().unwrap(),
                    [20, 40, 100],
                    Arc::from(["ulaw".to_owned()]),
                    || {
                        checks += 1;
                        checks == 1
                    }
                )
                .is_none()
        );
        assert_eq!(checks, 1);
    }
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod runtime_resource_regression {
    use super::*;
    use std::num::{NonZeroU16, NonZeroU64};

    #[test]
    fn native_runtime_startup_fd_exhaustion_rejects_both_workers() {
        const CHILD: &str = "RPTADV_TEST_RUNTIME_FD_EXHAUSTION_CHILD";
        const NAME: &str = "iax::gateway_outbound::manager::runtime_resource_regression::native_runtime_startup_fd_exhaustion_rejects_both_workers";
        if std::env::var_os(CHILD).is_none() {
            // Restrict only the isolated child process, never the test runner
            // or any other station process. Preserve normal profile collection.
            let child = std::process::Command::new("/bin/sh")
                .args(["-c", "ulimit -n 64; exec \"$@\"", "sh"])
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(child.status.success(), "{child:?}");
            let stdout = String::from_utf8(child.stdout).unwrap();
            assert!(stdout.contains("ACTUAL_NATIVE_RUNTIME_FD_EXHAUSTION_PASS"));
            assert!(stdout.contains("test result: ok. 1 passed; 0 failed"));
            print!("{stdout}");
            return;
        }

        let sdk = crate::gateway_pcm_test_sdk();
        let owner = Outbound::new(sdk, Uuid::new_v4()).unwrap();
        let mut held = Vec::new();
        loop {
            match std::fs::File::open("/dev/null") {
                Ok(file) => {
                    held.push(file);
                    assert!(held.len() < 64, "child descriptor bound was not applied");
                }
                Err(error) => {
                    assert_eq!(error.raw_os_error(), Some(24));
                    break;
                }
            }
        }
        let inbound = crate::iax::gateway_inbound_lease::LeaseExecutor::new();
        assert!(matches!(inbound, Err(error) if error.raw_os_error() == Some(24)));
        let authority = Authority {
            station: [1; 16],
            account: [2; 16],
            generation: NonZeroU64::MIN,
            wire: NonZeroU64::new(716701).unwrap(),
            port: NonZeroU16::new(4569).unwrap(),
        };
        assert!(
            owner
                .originate(
                    authority,
                    "716702",
                    "127.0.0.1:4569".parse().unwrap(),
                    [20, 40, 80],
                    Arc::from(["ulaw".to_owned()]),
                    || true,
                )
                .is_none()
        );
        // A failed worker never publishes a usable lease. Release the
        // synthetic file descriptors before the child exits and writes coverage.
        drop(owner);
        drop(held);
        println!("ACTUAL_NATIVE_RUNTIME_FD_EXHAUSTION_PASS");
    }
}

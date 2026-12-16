//! Bounded dial-only workers for the synchronous Product originate callback.
//! The hardware and serial peer callbacks never wait for call setup.
use super::{Authority, Dial, Duration, Gateway, Route, timeout};
use std::{
    ffi::OsString,
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::Instant,
};
use tokio::sync::oneshot;

const LIMIT: usize = 16;
const SETUP: Duration = Duration::from_secs(7);

pub(crate) struct Outbound {
    target: Gateway,
    jobs: Mutex<Vec<Job>>,
}

struct Job {
    stop: Option<oneshot::Sender<()>>,
    thread: JoinHandle<std::io::Result<()>>,
}

enum Reply {
    Check(mpsc::SyncSender<()>),
    Ready(Box<Route>),
}

impl Outbound {
    pub(crate) fn select(
        flag: Option<OsString>,
    ) -> Result<Option<Self>, crate::runtime::RuntimeError> {
        match flag {
            None => Ok(None),
            Some(value) if value == "1" => Ok(Some(Self::new(Gateway::systemd_dial()))),
            Some(_) => Err(crate::runtime::RuntimeError::Start),
        }
    }

    pub(crate) fn new(target: Gateway) -> Self {
        Self {
            target,
            jobs: Mutex::default(),
        }
    }

    fn reap(jobs: &mut Vec<Job>) {
        for task in jobs.extract_if(.., |job| job.thread.is_finished()) {
            let _ = task.thread.join();
        }
    }
    /// Stop after Product has drained the wrappers. Never wait for a paused
    /// process while holding the station lock or a native peer borrow.
    pub(crate) fn stop(&self) -> bool {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        for job in jobs.iter_mut() {
            job.stop.take();
        }
        Self::reap(&mut jobs);
        jobs.is_empty()
    }

    /// This is the original non-audio, synchronous Product origination path.
    /// The opaque current check and the caller's borrowed context never leave
    /// their thread. Only copied call settings cross the setup queue.
    pub(crate) fn originate(
        &self,
        local: Authority,
        codecs: Arc<[String]>,
        dial: Dial<'_>,
        mut current: impl FnMut() -> bool,
    ) -> Option<Route> {
        let begin = Instant::now();
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            Self::reap(&mut jobs);
            if jobs.len() >= LIMIT {
                return None;
            }
            let owner = Gateway {
                path: self.target.path.clone(),
                ..self.target
            };
            let Dial {
                destination,
                address,
                jitter_ms,
                expires,
            } = dial;
            let remote = destination.to_owned();
            let (stop, shutdown) = oneshot::channel();
            let thread = std::thread::Builder::new()
                .name("rpt-asl-dial".into())
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    runtime.block_on(async move {
                        let dial = Dial {
                            destination: &remote,
                            address,
                            jitter_ms,
                            expires,
                        };
                        tokio::select! {
                            biased;
                            _=shutdown=>{},
                            _=run(owner,local,codecs,dial,tx)=>{},
                        }
                    });
                    Ok(())
                })
                .ok()?;
            jobs.push(Job {
                stop: Some(stop),
                thread,
            });
        }
        loop {
            let reply = rx.recv_timeout(SETUP.checked_sub(begin.elapsed())?).ok()?;
            current().then_some(())?;
            match reply {
                Reply::Check(resume) => resume.try_send(()).ok()?,
                Reply::Ready(route) => return Some(*route),
            }
        }
    }
}

async fn run(
    owner: Gateway,
    local: Authority,
    codecs: Arc<[String]>,
    dial: Dial<'_>,
    tx: mpsc::SyncSender<Reply>,
) -> Option<()> {
    let (active, peer) = timeout(SETUP, async {
        let prepared = owner.prepare(local, &codecs, None).await?;
        let active = prepared.activate().await?.with_scheduled();
        active
            .dial(dial, || {
                let (resume, ack) = mpsc::sync_channel(1);
                tx.try_send(Reply::Check(resume))
                    .ok()
                    .and_then(|()| ack.recv_timeout(Duration::from_millis(500)).ok())
                    .is_some()
            })
            .await
    })
    .await
    .ok()?
    .ok()?;
    let active = if let Some(peer) = peer {
        // The queue owner observes wrapper drop directly. An abandoned
        // station publication cannot hold an outbound socket open.
        active
            .supervise(peer, |route| async move {
                let _ = tx.try_send(Reply::Ready(Box::new(route)));
                std::future::pending().await
            })
            .await
            .ok()?
    } else {
        drop(tx);
        active
    };
    active.withdraw().await.ok()?;
    Some(())
}

#[cfg(test)]
#[test]
fn no_attempt_starts_while_every_supervisor_is_busy() {
    use std::num::{NonZeroU16, NonZeroU64};
    let owner = Outbound::new(Gateway::systemd_dial());
    for _ in 0..LIMIT {
        let (stop, rx) = oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _ = rx.blocking_recv();
            Ok(())
        });
        owner.jobs.lock().unwrap().push(Job {
            stop: Some(stop),
            thread,
        });
    }
    let local = Authority {
        station: [1; 16],
        account: [2; 16],
        generation: NonZeroU64::MIN,
        wire: NonZeroU64::MIN,
        port: NonZeroU16::MIN,
    };
    let dial = Dial {
        destination: "716799",
        address: "127.0.0.1:4569".parse().unwrap(),
        jitter_ms: [20, 40, 100],
        expires: u64::MAX,
    };
    assert!(
        owner
            .originate(local, Arc::from(["ulaw".into()]), dial, || panic!(
                "over capacity"
            ))
            .is_none()
    );
    let stop = Instant::now() + Duration::from_secs(1);
    while !owner.stop() {
        assert!(Instant::now() < stop);
        std::thread::yield_now();
    }
}

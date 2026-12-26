//! Local authenticated registrar mock used only by native host tests.
use super::{EXCHANGE, LIMIT, Uuid, json};
use rptadv_station_ipc::{Channel, service_uid};
use std::{
    fs, io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};
use tokio::{net::UnixListener, sync::oneshot, task::JoinSet, time::timeout};

/// Unix registrar endpoint with explicit control over completion of each request.
pub struct Fixture {
    path: PathBuf,
    events: mpsc::Receiver<Exchange>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

/// Activated mock request. Retain it to keep the registrar pending and withdrawal open.
pub struct Exchange {
    /// Exact selected URL, without any secret.
    pub endpoint: String,
    _release: oneshot::Sender<()>,
}

impl Fixture {
    /// Bind a private local socket owned by this test process.
    pub fn new() -> io::Result<Self> {
        let root = std::env::temp_dir().join(format!("asl-{}", Uuid::new_v4().simple()));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let path = root.join("worker.sock");
        let socket = std::os::unix::net::UnixListener::bind(&path)?;
        socket.set_nonblocking(true)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (send, events) = mpsc::channel();
        let (stop, quit) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("rpt-reg-fixture".into())
            .spawn(move || {
                runtime.block_on(async move {
                    let listener = UnixListener::from_std(socket).unwrap();
                    let mut sessions = JoinSet::new();
                    tokio::select! {
                        _ = quit => {}
                        _ = async {
                            loop {
                                let (stream, _) = listener.accept().await.unwrap();
                                let events = send.clone();
                                sessions.spawn(async move { let _ = serve(stream, events).await; });
                                while sessions.try_join_next().is_some() {}
                            }
                        } => {}
                    }
                });
            })?;
        Ok(Self {
            path,
            events,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    /// Path to use only with the test-specific registrar constructor.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Wait for one activated registration to become observable.
    pub fn next(&self) -> Result<Exchange, mpsc::RecvTimeoutError> {
        self.events.recv_timeout(Duration::from_secs(5))
    }

    /// Check whether an unconsumed registration has activated.
    pub fn try_next(&self) -> Result<Exchange, mpsc::TryRecvError> {
        self.events.try_recv()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.take();
        self.thread.take().unwrap().join().unwrap();
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(self.path.parent().unwrap());
    }
}

async fn serve(stream: tokio::net::UnixStream, events: mpsc::Sender<Exchange>) -> io::Result<()> {
    let (mut peer, grant, endpoint) = timeout(EXCHANGE, async {
        let mut peer = Channel::<LIMIT>::negotiate(stream, service_uid()).await?;
        peer.send(&json!({"worker":Uuid::new_v4(), "role":"registration"}))
            .await?;
        let frame = peer.receive().await?;
        let grant = frame["grant"].clone();
        let endpoint = frame["account"]["registrar"]["url"]
            .as_str()
            .filter(|_| frame["op"] == "prepare_registration")
            .ok_or(io::ErrorKind::InvalidData)?;
        peer.send(&json!({"state":"prepared","grant":grant}))
            .await?;
        Ok::<_, io::Error>((peer, grant, endpoint.to_owned()))
    })
    .await??;
    let (hold, release) = oneshot::channel();
    let mut release = Some(release);
    let mut event = Some(Exchange {
        endpoint,
        _release: hold,
    });
    loop {
        let request = peer.receive().await?;
        if request["grant"] != grant {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        match request["op"].as_str() {
            Some("activate") => {
                let event = event.take().ok_or(io::ErrorKind::InvalidData)?;
                events.send(event).map_err(io::Error::other)?;
                peer.send(&json!({"state":"active","registration":"pending","grant":grant}))
                    .await?;
            }
            Some("observe") if event.is_none() => {
                let pending = release.as_mut().is_some_and(|waiting| {
                    matches!(waiting.try_recv(), Err(oneshot::error::TryRecvError::Empty))
                });
                if !pending {
                    release = None;
                }
                let status = if pending { "pending" } else { "retry" };
                peer.send(&json!({"state":"active","registration":status,"grant":grant}))
                    .await?;
            }
            Some("withdraw") => {
                if event.is_none() {
                    if let Some(waiting) = release.take() {
                        let _ = waiting.await;
                    }
                }
                return peer.send(&json!({"state":"withdrawn","grant":grant})).await;
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::allstarlink::registration::{ManagedRegistrar, RegistrarIdentity, RegistrarState};
    use std::{
        num::{NonZeroU16, NonZeroU64},
        time::Instant,
    };

    #[test]
    fn releases_withdrawal_only_after_the_fixture_exchange_retires() {
        let fixture = Fixture::new().unwrap();
        let one = NonZeroU64::MIN;
        let mut registrar = ManagedRegistrar::prepare(
            RegistrarIdentity {
                station: [1; 16],
                account: [2; 16],
                record_version: [3; 16],
                attempt: one,
            },
            one,
            Some("https://retire.invalid/"),
            NonZeroU16::MIN,
            60,
            Some("synthetic"),
        )
        .unwrap();
        registrar.start_fixture(fixture.path().into()).unwrap();
        let live = fixture.next().unwrap();
        assert_eq!(live.endpoint, "https://retire.invalid/");
        assert_eq!(registrar.state(), RegistrarState::Pending);
        assert!(
            !registrar.withdraw(),
            "the exact exchange still holds its receipt"
        );
        assert_eq!(registrar.state(), RegistrarState::Withdrawn);
        drop(live);
        let deadline = Instant::now() + Duration::from_secs(4);
        while !registrar.withdraw() {
            assert!(
                Instant::now() < deadline,
                "worker did not confirm withdrawal"
            );
            thread::sleep(Duration::from_millis(4));
        }
        assert!(matches!(fixture.try_next(), Err(mpsc::TryRecvError::Empty)));
    }
}

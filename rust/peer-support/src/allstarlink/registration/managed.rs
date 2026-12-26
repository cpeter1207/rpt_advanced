//! Synchronous controller ownership of one asynchronous registrar grant.
use super::{Authority, Prepared, SecretBytes, Settings as Registration, State, Uuid};
use std::{
    io,
    num::{NonZeroU16, NonZeroU64},
    sync::{Arc, Mutex, OnceLock, mpsc},
    thread::JoinHandle,
    time::Duration,
};
use tokio::sync::oneshot;

/// Exact private registrar identity independently selected by the host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RegistrarIdentity {
    /// Registered station port.
    pub station: [u8; 16],
    /// Registered AllStarLink account.
    pub account: [u8; 16],
    /// Exact version of the encrypted private record.
    pub record_version: [u8; 16],
    /// Unique local registrar attempt.
    pub attempt: NonZeroU64,
}

/// Stable status codes consumed by the existing Product ABI.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegistrarState {
    /// Prepared without starting the worker.
    Dormant = 1,
    /// First request is scheduled or still in progress.
    Pending = 2,
    /// The selected registrar confirmed this attempt.
    Registered = 3,
    /// The selected worker is waiting to retry.
    Retry = 4,
    /// The prior attempt cannot publish another state.
    Withdrawn = 5,
}

impl From<State> for RegistrarState {
    fn from(state: State) -> Self {
        match state {
            State::Pending => Self::Pending,
            State::Registered => Self::Registered,
            State::Retry => Self::Retry,
        }
    }
}

/// The only AllStarLink registrar available to the hosts.
pub struct ManagedRegistrar {
    remote: Remote,
}

impl ManagedRegistrar {
    /// Borrow validated settings and keep the credential out of every log and public state.
    pub fn prepare(
        identity: RegistrarIdentity,
        node: NonZeroU64,
        url: Option<&str>,
        port: NonZeroU16,
        seconds: u16,
        password: Option<&str>,
    ) -> Option<Self> {
        let endpoint = url.filter(|url| url.starts_with("https://"))?;
        let password = password.filter(|s| (1..=4096).contains(&s.len()))?;
        if !(30..=600).contains(&seconds) || identity.record_version == [0; 16] {
            return None;
        }
        let settings = Settings {
            authority: Authority {
                station: identity.station,
                account: identity.account,
                generation: identity.attempt,
                wire: node,
                port,
            },
            endpoint: endpoint.into(),
            seconds,
            version: identity.record_version,
            secret: Arc::new(SecretBytes::new(password.as_bytes().to_vec())),
        };
        Some(Self {
            remote: Remote::new(settings),
        })
    }

    /// Retain the previous selection for reversal as a distinct dormant attempt.
    pub fn replacement(&self, attempt: NonZeroU64) -> Self {
        let mut settings = self.remote.settings.clone();
        settings.authority.generation = attempt;
        Self {
            remote: Remote::new(settings),
        }
    }

    /// Start after local selection and require an activation receipt.
    pub fn start(&mut self) -> io::Result<()> {
        self.remote.start(Duration::from_secs(5), Source::Systemd)
    }

    /// Start using the credential-checked local test fixture instead of the packaged socket.
    #[cfg(feature = "allstarlink-fixture")]
    pub fn start_fixture(&mut self, path: std::path::PathBuf) -> io::Result<()> {
        self.remote
            .start(Duration::from_secs(5), Source::Fixture(path))
    }

    /// Return status only for this selected attempt.
    pub fn state(&self) -> RegistrarState {
        *self.remote.state.lock().unwrap()
    }

    /// Fence late responses immediately; wait for the exact withdrawal receipt.
    pub fn withdraw(&mut self) -> bool {
        self.remote.withdraw()
    }
}

fn station() -> Uuid {
    static STATION: OnceLock<Uuid> = OnceLock::new();
    *STATION.get_or_init(Uuid::new_v4)
}

#[derive(Clone)]
struct Settings {
    authority: Authority,
    endpoint: Arc<str>,
    seconds: u16,
    version: [u8; 16],
    secret: Arc<SecretBytes>,
}

enum Source {
    Systemd,
    #[cfg(feature = "allstarlink-fixture")]
    Fixture(std::path::PathBuf),
}

struct Remote {
    settings: Settings,
    state: Arc<Mutex<RegistrarState>>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<bool>>,
    confirmed: bool,
}

impl Remote {
    fn new(settings: Settings) -> Self {
        Self {
            settings,
            state: Arc::new(Mutex::new(RegistrarState::Dormant)),
            stop: None,
            thread: None,
            confirmed: true,
        }
    }

    // Only the non-audio frontend can start a dormant, unpublished
    // registrar. A missing activation receipt cannot publish success.
    fn start(&mut self, confirmation: Duration, source: Source) -> io::Result<()> {
        if *self.state.lock().unwrap() != RegistrarState::Dormant {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (ready, receipt) = mpsc::sync_channel(1);
        let (cancel, stop) = oneshot::channel();
        let settings = self.settings.clone();
        let state = Arc::clone(&self.state);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let thread = std::thread::Builder::new()
            .name("rpt-asl-reg".into())
            .spawn(move || {
                let confirmed = runtime.block_on(drive(source, settings, &state, ready, stop));
                *state.lock().unwrap() = RegistrarState::Withdrawn;
                confirmed
            })?;
        self.stop = Some(cancel);
        self.thread = Some(thread);
        self.confirmed = false;
        match receipt.recv_timeout(confirmation) {
            Ok(()) => Ok(()),
            Err(error) => {
                *self.state.lock().unwrap() = RegistrarState::Withdrawn;
                self.stop.take();
                if error == mpsc::RecvTimeoutError::Disconnected {
                    self.join();
                }
                Err(io::ErrorKind::NotConnected.into())
            }
        }
    }
    fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.confirmed = thread.join().unwrap_or(false);
        }
    }
    fn withdraw(&mut self) -> bool {
        *self.state.lock().unwrap() = RegistrarState::Withdrawn;
        self.stop.take();
        if self.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            self.join();
        }
        self.confirmed
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.stop.take();
        self.join();
    }
}

fn report(state: &Mutex<RegistrarState>, next: RegistrarState) {
    let mut visible = state.lock().unwrap();
    if *visible != RegistrarState::Withdrawn {
        *visible = next;
    }
}

// Preparation cannot cause an HTTPS request. From the first activation
// attempt onward only an exact withdrawal can release the credential.
async fn drive(
    source: Source,
    settings: Settings,
    state: &Mutex<RegistrarState>,
    ready: mpsc::SyncSender<()>,
    mut stop: oneshot::Receiver<()>,
) -> bool {
    let registration = Registration {
        endpoint: &settings.endpoint,
        interval_s: settings.seconds,
        record_version: settings.version,
        credential: &settings.secret,
    };
    let attempt = match source {
        Source::Systemd => Prepared::connect(station(), settings.authority, registration).await,
        #[cfg(feature = "allstarlink-fixture")]
        Source::Fixture(path) => {
            Prepared::connect_at(
                &path,
                rptadv_station_ipc::service_uid(),
                std::process::id().try_into().unwrap(),
                station(),
                settings.authority,
                registration,
            )
            .await
        }
    };
    drop(settings);
    let Ok(prepared) = attempt else {
        return true;
    };
    if stop
        .try_recv()
        .is_err_and(|e| e == oneshot::error::TryRecvError::Closed)
    {
        return prepared.withdraw().await.is_ok();
    }
    let Ok(mut active) = prepared.activate().await else {
        return false;
    };
    report(state, active.state.into());
    let _ = ready.send(());
    loop {
        tokio::select! {
            biased;
            _=&mut stop=>return active.withdraw().await.is_ok(),
            // Refresh the public status within the existing five-second
            // observation window, allowing for a full control exchange.
            _=tokio::time::sleep(Duration::from_secs(2))=>{
                let Ok(current)=active.observe().await else{return false;};
                active=current;
                report(state, active.state.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retiring_a_dormant_candidate_does_not_change_its_replacement() {
        let one = NonZeroU64::MIN;
        let two = NonZeroU64::new(2).unwrap();
        let identity = RegistrarIdentity {
            station: [1; 16],
            account: [2; 16],
            record_version: [3; 16],
            attempt: one,
        };
        let mut first = ManagedRegistrar::prepare(
            identity,
            one,
            Some("https://localhost.invalid/"),
            NonZeroU16::MIN,
            60,
            Some("synthetic"),
        )
        .unwrap();
        assert_eq!(first.state(), RegistrarState::Dormant);
        assert_eq!(first.remote.settings.authority.generation, one);
        assert!(first.withdraw());
        assert_eq!(first.state(), RegistrarState::Withdrawn);
        let revived = first.replacement(two);
        assert_eq!(revived.state(), RegistrarState::Dormant);
        assert_eq!(revived.remote.settings.authority.generation, two);
        assert_eq!(revived.remote.settings.version, identity.record_version);
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    fn prepare(version: [u8; 16], seconds: u16) -> Option<ManagedRegistrar> {
        ManagedRegistrar::prepare(
            RegistrarIdentity {
                station: [1; 16],
                account: [2; 16],
                record_version: version,
                attempt: NonZeroU64::MIN,
            },
            NonZeroU64::new(716701).unwrap(),
            Some("https://localhost.invalid/"),
            NonZeroU16::new(4569).unwrap(),
            seconds,
            Some("synthetic"),
        )
    }

    #[test]
    fn only_versioned_registrars_in_the_refresh_window_can_be_selected() {
        assert!(prepare([0; 16], 60).is_none());
        for seconds in [29, 601] {
            assert!(prepare([3; 16], seconds).is_none());
        }
        for seconds in [30, 600] {
            let mut registrar = prepare([3; 16], seconds).unwrap();
            assert_eq!(registrar.state(), RegistrarState::Dormant);
            assert!(registrar.withdraw());
            for state in [State::Pending, State::Retry, State::Registered] {
                report(&registrar.remote.state, state.into());
                assert_eq!(registrar.state(), RegistrarState::Withdrawn);
            }
        }
    }

    #[cfg(feature = "allstarlink-fixture")]
    #[test]
    fn registrar_start_timeout_is_withdrawn_before_a_late_worker_can_publish() {
        let path = std::env::temp_dir().join(format!("asl-start-timeout-{}.sock", Uuid::new_v4()));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let mut registrar = prepare([3; 16], 60).unwrap();
        let result = registrar
            .remote
            .start(Duration::from_millis(50), Source::Fixture(path.clone()));
        let state_at_timeout = registrar.state();
        drop(listener);
        std::fs::remove_file(path).unwrap();
        registrar.remote.join();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotConnected);
        assert_eq!(state_at_timeout, RegistrarState::Withdrawn);
        assert!(registrar.withdraw());
        assert_eq!(registrar.state(), RegistrarState::Withdrawn);
    }

    #[cfg(feature = "allstarlink-fixture")]
    #[tokio::test]
    async fn cancelled_preparation_withdraws_without_activation() {
        let fixture = crate::allstarlink::registration::fixture::Fixture::new().unwrap();
        let registrar = prepare([3; 16], 60).unwrap();
        let (ready, receipt) = mpsc::sync_channel(1);
        let (cancel, stop) = oneshot::channel();
        drop(cancel);
        let confirmed = tokio::time::timeout(
            Duration::from_secs(5),
            drive(
                Source::Fixture(fixture.path().to_owned()),
                registrar.remote.settings.clone(),
                &registrar.remote.state,
                ready,
                stop,
            ),
        )
        .await
        .expect("cancelled local preparation did not withdraw");
        assert!(confirmed);
        assert!(matches!(
            receipt.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(matches!(fixture.try_next(), Err(mpsc::TryRecvError::Empty)));
    }

    #[cfg(feature = "allstarlink-fixture")]
    #[test]
    fn unavailable_registrar_socket_retires_the_exact_attempt() {
        let missing = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let mut registrar = prepare([3; 16], 60).unwrap();
        let failure = registrar.start_fixture(missing.clone()).unwrap_err();
        assert_eq!(failure.kind(), io::ErrorKind::NotConnected);
        assert_eq!(registrar.state(), RegistrarState::Withdrawn);
        assert!(registrar.withdraw());
        let retired = registrar.start_fixture(missing).unwrap_err();
        assert_eq!(retired.kind(), io::ErrorKind::InvalidInput);
        let replacement = registrar.replacement(NonZeroU64::new(2).unwrap());
        assert_eq!(replacement.state(), RegistrarState::Dormant);
    }
}

#[cfg(test)]
#[cfg(feature = "allstarlink-fixture")]
mod connection_lifecycle_tests {
    use super::*;
    use crate::allstarlink::registration::fixture::Fixture;

    #[tokio::test]
    async fn lost_activation_receipt_never_reports_a_live_registrar() {
        use crate::allstarlink::registration::LIMIT;
        use rptadv_station_ipc::{Channel, service_uid};
        use serde_json::json;
        use std::os::unix::fs::DirBuilderExt;
        let root = std::env::temp_dir().join(format!("asl-receipt-{}", Uuid::new_v4().simple()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .unwrap();
        let path = root.join("worker.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let registrar = ManagedRegistrar::prepare(
            RegistrarIdentity {
                station: [1; 16],
                account: [2; 16],
                record_version: [3; 16],
                attempt: NonZeroU64::MIN,
            },
            NonZeroU64::MIN,
            Some("https://localhost.invalid/"),
            NonZeroU16::MIN,
            60,
            Some("synthetic"),
        )
        .unwrap();
        let (ready, receipt) = mpsc::sync_channel(1);
        let (_keep_running, stop) = oneshot::channel();
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut worker = Channel::<LIMIT>::negotiate(stream, service_uid())
                .await
                .unwrap();
            worker
                .send(&json!({"worker":Uuid::new_v4(),"role":"registration"}))
                .await
                .unwrap();
            let prepare = worker.receive().await.unwrap();
            assert_eq!(prepare["op"], "prepare_registration");
            let grant = &prepare["grant"];
            worker
                .send(&json!({"state":"prepared","grant":grant}))
                .await
                .unwrap();
            assert_eq!(
                worker.receive().await.unwrap(),
                json!({"op":"activate","grant":grant})
            );
            // The worker loses its connection before acknowledging activation.
        };
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                drive(
                    Source::Fixture(path.clone()),
                    registrar.remote.settings.clone(),
                    &registrar.remote.state,
                    ready,
                    stop
                ),
                server
            )
            .0
        })
        .await;
        drop(listener);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
        assert!(!result.expect("activation must fail on the lost receipt"));
        assert!(matches!(
            receipt.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert_eq!(registrar.state(), RegistrarState::Dormant);
    }

    #[test]
    fn closed_local_registrar_connection_retires_active_worker_without_receipt() {
        let fixture = Fixture::new().unwrap();
        let mut registrar = ManagedRegistrar::prepare(
            RegistrarIdentity {
                station: [1; 16],
                account: [2; 16],
                record_version: [3; 16],
                attempt: NonZeroU64::MIN,
            },
            NonZeroU64::MIN,
            Some("https://localhost.invalid/"),
            NonZeroU16::MIN,
            60,
            Some("synthetic"),
        )
        .unwrap();

        registrar.start_fixture(fixture.path().into()).unwrap();
        let exchange = fixture.next().unwrap();
        assert_eq!(exchange.endpoint, "https://localhost.invalid/");
        assert_eq!(registrar.state(), RegistrarState::Pending);
        drop(exchange);
        // End the fixture listener and all its sessions.
        drop(fixture);
        // The worker must detect the closed session during observation;
        // no withdrawal receipt can be confirmed.
        registrar.remote.join();
        assert_eq!(registrar.state(), RegistrarState::Withdrawn);
        assert!(!registrar.withdraw());
    }
}

#[cfg(test)]
mod installed_lifecycle_tests {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::time::Instant;

    #[test]
    #[ignore = "requires the separate signed AMD64 systemd companion fixture"]
    fn installed_registrar_starts_and_retires_on_loopback() {
        assert_eq!(std::env::var("RPTADV_SIGNED_COMPANION").as_deref(), Ok("1"));
        assert_eq!(
            std::fs::read_to_string("/proc/1/comm").unwrap().trim(),
            "systemd"
        );
        let parent = std::env::var("RPTADV_TEST_PARENT_NETNS").unwrap();
        assert!(parent.starts_with("net:[") && parent.ends_with(']'));
        assert_ne!(
            std::fs::read_link("/proc/self/ns/net").unwrap(),
            std::path::PathBuf::from(parent)
        );
        let interfaces: Vec<_> = std::fs::read_dir("/sys/class/net")
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(interfaces, [std::ffi::OsString::from("lo")]);
        let socket = std::fs::symlink_metadata("/run/rpt-advanced-asl-register.sock").unwrap();
        assert!(socket.file_type().is_socket());
        let station_uid = rptadv_station_ipc::local_service_uid("rpt-advanced").unwrap();
        assert_ne!(station_uid, 0);
        assert_eq!(rptadv_station_ipc::service_uid(), station_uid);
        assert_eq!(socket.uid(), station_uid);

        // The real packaged worker authenticates the caller and owns the
        // registration lifecycle. Nothing is listening on this isolated
        // loopback destination; no successful HTTPS registration is expected.
        let mut registrar = ManagedRegistrar::prepare(
            RegistrarIdentity {
                station: *Uuid::new_v4().as_bytes(),
                account: *Uuid::new_v4().as_bytes(),
                record_version: *Uuid::new_v4().as_bytes(),
                attempt: NonZeroU64::MIN,
            },
            NonZeroU64::new(716701).unwrap(),
            Some("https://127.0.0.1:1/"),
            NonZeroU16::new(4569).unwrap(),
            60,
            Some("offline-companion-fixture"),
        )
        .unwrap();
        assert_eq!(registrar.state(), RegistrarState::Dormant);
        registrar
            .start()
            .expect("installed registrar activation receipt");
        assert!(matches!(
            registrar.state(),
            RegistrarState::Pending | RegistrarState::Retry
        ));
        let deadline = Instant::now() + Duration::from_secs(8);
        while !registrar.withdraw() {
            assert_eq!(registrar.state(), RegistrarState::Withdrawn);
            assert!(
                Instant::now() < deadline,
                "installed registrar did not retire"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(registrar.state(), RegistrarState::Withdrawn);
    }
}

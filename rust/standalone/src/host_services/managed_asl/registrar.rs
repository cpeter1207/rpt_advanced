//! One selected HTTPS registrar per encrypted credential record. The same
//! frontend holds the previous attempt until withdrawal is confirmed.
use super::{Authority, RegistrarIdentity, RegistrarState};
use crate::{
    iax::gateway::{Gateway, Registration},
    registration::ManagedRegistrar as Native,
    runtime::RuntimeError,
};
use rptadv_peer_support::sealed_records::SecretBytes;
use std::{
    ffi::OsString,
    io,
    num::{NonZeroU16, NonZeroU64},
    sync::{Arc, Mutex, OnceLock, mpsc},
    thread::JoinHandle,
    time::Duration,
};
use tokio::sync::oneshot;

#[cfg(test)]
mod tests;

fn select(value: Option<OsString>) -> Result<Option<Gateway>, ()> {
    match value {
        None => Ok(None),
        Some(flag) if flag == "1" => Ok(Some(Gateway::systemd_registration())),
        Some(_) => Err(()),
    }
}

// All station selections in this process share its immutable startup setting.
pub(super) fn configured() -> Result<Option<&'static Gateway>, RuntimeError> {
    static POLICY: OnceLock<Result<Option<Gateway>, ()>> = OnceLock::new();
    POLICY
        .get_or_init(|| select(std::env::var_os("RPT_ADVANCED_ASL_REGISTER_GATEWAY")))
        .as_ref()
        .map(Option::as_ref)
        .map_err(|_| RuntimeError::Start)
}

pub(super) enum ManagedRegistrar {
    Local(Native),
    Remote(Box<Remote>),
}

impl ManagedRegistrar {
    pub(super) fn prepare(
        identity: RegistrarIdentity,
        node: NonZeroU64,
        url: Option<&str>,
        port: NonZeroU16,
        seconds: u16,
        password: Option<&str>,
    ) -> Option<Self> {
        Self::prepare_for(
            configured().ok()?,
            identity,
            node,
            url,
            port,
            seconds,
            password,
        )
    }
    fn prepare_for(
        owner: Option<&Gateway>,
        identity: RegistrarIdentity,
        node: NonZeroU64,
        url: Option<&str>,
        port: NonZeroU16,
        seconds: u16,
        password: Option<&str>,
    ) -> Option<Self> {
        let Some(owner) = owner else {
            return Native::prepare(identity, node, url, port, seconds, password).map(Self::Local);
        };
        let endpoint = url.filter(|s| s.starts_with("https://"))?;
        let password = password.filter(|s| (1..=4096).contains(&s.len()))?;
        if !(30..=600).contains(&seconds) {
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
        Some(Self::Remote(Box::new(Remote::new(owner, settings))))
    }

    pub(super) fn replacement(&self, attempt: NonZeroU64) -> Self {
        match self {
            Self::Local(local) => Self::Local(local.replacement(attempt)),
            Self::Remote(remote) => {
                let mut settings = remote.settings.clone();
                settings.authority.generation = attempt;
                Self::Remote(Box::new(Remote::new(&remote.owner, settings)))
            }
        }
    }

    pub(super) fn start(&mut self) -> io::Result<()> {
        match self {
            Self::Local(local) => local.start(),
            Self::Remote(remote) => remote.start(Duration::from_secs(5)),
        }
    }
    pub(super) fn state(&self) -> RegistrarState {
        match self {
            Self::Local(local) => local.state(),
            Self::Remote(remote) => *remote.state.lock().unwrap(),
        }
    }
    pub(super) fn withdraw(&mut self) -> bool {
        match self {
            Self::Local(local) => local.withdraw(),
            Self::Remote(remote) => remote.withdraw(),
        }
    }
}

#[derive(Clone)]
struct Settings {
    authority: Authority,
    endpoint: Arc<str>,
    seconds: u16,
    version: [u8; 16],
    secret: Arc<SecretBytes>,
}

pub(super) struct Remote {
    owner: Gateway,
    settings: Settings,
    state: Arc<Mutex<RegistrarState>>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<bool>>,
    confirmed: bool,
}

impl Remote {
    fn new(owner: &Gateway, settings: Settings) -> Self {
        Self {
            owner: owner.session(),
            settings,
            state: Arc::new(Mutex::new(RegistrarState::Dormant)),
            stop: None,
            thread: None,
            confirmed: true,
        }
    }

    // Only the non-audio frontend can start a dormant, unpublished
    // registrar. A missing activation receipt cannot publish success.
    fn start(&mut self, confirmation: Duration) -> io::Result<()> {
        if *self.state.lock().unwrap() != RegistrarState::Dormant {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (ready, receipt) = mpsc::sync_channel(1);
        let (cancel, stop) = oneshot::channel();
        let owner = self.owner.session();
        let settings = self.settings.clone();
        let state = Arc::clone(&self.state);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let thread = std::thread::Builder::new()
            .name("rpt-asl-reg".into())
            .spawn(move || {
                let confirmed = runtime.block_on(drive(owner, settings, &state, ready, stop));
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
    owner: Gateway,
    settings: Settings,
    state: &Mutex<RegistrarState>,
    ready: mpsc::SyncSender<()>,
    mut stop: oneshot::Receiver<()>,
) -> bool {
    let attempt = owner
        .prepare_registration(
            settings.authority,
            Registration {
                endpoint: &settings.endpoint,
                interval_s: settings.seconds,
                record_version: settings.version,
                credential: &settings.secret,
            },
        )
        .await;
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
    report(state, active.registration().unwrap());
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
                report(state,active.registration().unwrap());
            }
        }
    }
}

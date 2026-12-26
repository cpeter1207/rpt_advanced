//! Publish only the confirmed set. Initial discovery and durable upload
//! metadata reads stay on the control and voice threads, outside the station.
use rpt_advanced_core::{
    config::resources::{candidate::ResourceScope, generation::RuntimeConfiguration},
    runtime::OrdinaryMediaAuthority,
};
use rptadv_media_ipc::{OnAirScope, OnAirVoice, connect_speech_control, send_on_air_snapshot};
use std::{
    io::{self, ErrorKind},
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;

#[cfg(test)]
thread_local! {
    static STARTUP_PAUSE: std::cell::RefCell<Option<(std::sync::mpsc::SyncSender<()>, std::sync::mpsc::Receiver<()>)>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct ConfirmedSet {
    configuration: Arc<RuntimeConfiguration>,
    voices: OnceLock<Arc<[OnAirVoice]>>,
    authorities: Vec<OrdinaryMediaAuthority>,
    rows: Vec<OnAirScope>,
}

fn row(owner: &OrdinaryMediaAuthority) -> Option<OnAirScope> {
    if !owner.admits_new_work() {
        return None;
    }
    Some(OnAirScope {
        port: owner.port().uuid(),
        catalog: owner.catalog_correlation()?,
        generation: owner.generation(),
    })
}

fn validate_scope(scope: OnAirScope) -> Result<OnAirScope, ErrorKind> {
    if scope.port.is_nil() || scope.catalog.is_nil() || scope.generation == 0 {
        return Err(ErrorKind::InvalidData);
    }
    Ok(scope)
}

impl ConfirmedSet {
    /// Called on the serialized Product final confirmation turn, with the
    /// complete iterator from confirm_station_replacements_with_media.
    pub(crate) fn capture<'a>(
        owners: impl Iterator<Item = &'a OrdinaryMediaAuthority>,
        configuration: Arc<RuntimeConfiguration>,
    ) -> io::Result<Arc<Self>> {
        let (authorities, rows) = owners
            .map(|owner| {
                let scope = row(owner).ok_or(ErrorKind::InvalidData)?;
                Ok::<_, ErrorKind>((owner.clone(), validate_scope(scope)?))
            })
            .collect::<Result<(Vec<_>, Vec<_>), _>>()?;
        Ok(Arc::new(Self {
            configuration,
            authorities,
            rows,
            voices: OnceLock::new(),
        }))
    }

    /// Reuse a snapshot's opaque IDs on reconnect. No job supplies a pathname
    /// to the companion and no existing file is required for a cache hit.
    pub(crate) fn bindings(&self) -> io::Result<Arc<[OnAirVoice]>> {
        self.ensure_selected()?;
        if let Some(voices) = self.voices.get() {
            return Ok(Arc::clone(voices));
        }
        let mut bindings = Vec::new();
        for owner in &self.authorities {
            let scope = self
                .configuration
                .scopes
                .get(&ResourceScope::Port(owner.port()))
                .filter(|scope| std::ptr::eq(scope.messages.as_ref(), owner.messages()))
                .ok_or(ErrorKind::InvalidData)?;
            for name in scope.speech_selectors() {
                let selector = Path::new(name);
                bindings.push(OnAirVoice {
                    port: owner.port().uuid(),
                    model: Uuid::new_v4(),
                    selector: selector.to_path_buf(),
                    fingerprint: super::voice_identity::voice_key(selector),
                });
            }
        }
        self.ensure_selected()?;
        Ok(Arc::clone(self.voices.get_or_init(|| bindings.into())))
    }

    fn ensure_selected(&self) -> io::Result<()> {
        self.still_selected()
            .then_some(())
            .ok_or_else(|| ErrorKind::Interrupted.into())
    }

    fn still_selected(&self) -> bool {
        self.authorities
            .iter()
            .all(OrdinaryMediaAuthority::admits_new_work)
    }
}

/// Off-audio latest-value channels. None in desired means no final
/// confirmation yet; explicitly confirmed zero ports is Some(empty set).
pub(crate) type Selection = watch::Receiver<Option<Arc<ConfirmedSet>>>;

/// Installed once for the dedicated upload thread. No access to ACKs or to
/// publication of new configurations. This gate is never taken by the owner,
/// media admission or playback. Only first binding races with the rename.
pub(crate) struct Promotions {
    desired: watch::Sender<Option<Arc<ConfirmedSet>>>,
    binding: Arc<std::sync::Mutex<()>>,
}

/// A selection change made by a voice upload can only remove or restore the
/// affected rows. Never apply the outcome to a replacement configuration.
pub(crate) struct Promotion<'a> {
    owner: &'a Promotions,
    _binding: std::sync::MutexGuard<'a, ()>,
    selector: &'a Path,
    prior: Option<Arc<ConfirmedSet>>,
    pair: Option<super::voice_identity::ManagedPair>,
    withdrawn: Option<Arc<ConfirmedSet>>,
}

impl Promotions {
    pub(crate) fn prepare<'a>(
        &'a self,
        selector: &'a Path,
        draft: &rptadv_peer_support::working_files::transaction::VoiceDraft,
    ) -> Promotion<'a> {
        let mut promotion = self.select(selector);
        if promotion.prior.is_some() {
            promotion.pair = super::voice_identity::ManagedPair::pin(draft);
        }
        promotion
    }

    fn select<'a>(&'a self, selector: &'a Path) -> Promotion<'a> {
        let binding = self.binding.lock().unwrap_or_else(|e| e.into_inner());
        let prior = self.desired.borrow().clone();
        // Capture an unbound selection before acquiring the writer lease.
        let prior = prior.filter(|set| {
            set.bindings().is_ok_and(|voices| {
                voices
                    .iter()
                    .any(|voice| voice.selector.as_os_str() == selector.as_os_str())
            })
        });
        Promotion {
            owner: self,
            _binding: binding,
            selector,
            prior,
            pair: None,
            withdrawn: None,
        }
    }

    fn replace(
        &self,
        prior: &Arc<ConfirmedSet>,
        voices: Arc<[OnAirVoice]>,
    ) -> Option<Arc<ConfirmedSet>> {
        let next = Arc::new(ConfirmedSet {
            configuration: Arc::clone(&prior.configuration),
            authorities: prior.authorities.clone(),
            rows: prior.rows.clone(),
            voices: OnceLock::from(voices),
        });
        let changed = self.desired.send_if_modified(|latest| {
            if latest.as_ref().is_some_and(|set| Arc::ptr_eq(set, prior)) && prior.still_selected()
            {
                *latest = Some(Arc::clone(&next));
                return true;
            }
            false
        });
        changed.then_some(next)
    }
}

impl Promotion<'_> {
    /// Invalidate in-flight permits before the model name can change. Even a
    /// control reconnect during the rename cannot offer a withdrawn selector.
    pub(crate) fn withdraw(&mut self) {
        let Some(prior) = self.prior.as_ref() else {
            return;
        };
        let retained = prior
            .voices
            .get()
            .expect("selected bindings")
            .iter()
            .filter(|voice| voice.selector.as_os_str() != self.selector.as_os_str())
            .cloned()
            .collect::<Vec<_>>();
        self.withdrawn = self.owner.replace(prior, retained.into());
    }

    /// A clean failure restores the same IDs with a fresh ACK. On uncertain
    /// storage or unproven identity leave the affected selector unavailable.
    pub(crate) fn finish(
        self,
        result: Result<(), rptadv_peer_support::working_files::immutable::InstallError>,
    ) {
        use rptadv_peer_support::working_files::immutable::InstallError;
        let (Some(prior), Some(withdrawn)) = (self.prior, self.withdrawn) else {
            return;
        };
        let original = prior.voices.get().expect("selected bindings");
        let voices = match result {
            Err(InstallError::DurabilityUnknown) => return,
            Err(_) => Arc::clone(original),
            Ok(()) => {
                let Some((old, new)) = self.pair.and_then(|pair| pair.keys(self.selector)) else {
                    return;
                };
                let mut voices = original.to_vec();
                for voice in &mut voices {
                    if voice.selector.as_os_str() == self.selector.as_os_str() {
                        if voice.fingerprint != old {
                            return;
                        }
                        voice.fingerprint = new;
                        voice.model = Uuid::new_v4();
                    }
                }
                voices.into()
            }
        };
        let _ = self.owner.replace(&withdrawn, voices);
    }
}

pub(crate) const ENDPOINT: &str = "/run/rpt-advanced-speech/prepare.sock";

/// One publisher is shared by the prepared station sessions. Only the host
/// starts a control connection, on its first confirmed configuration.
#[derive(Clone)]
pub(crate) struct Publisher {
    binding: Arc<std::sync::Mutex<()>>,
    cache: Option<Arc<Path>>,
    desired: watch::Sender<Option<Arc<ConfirmedSet>>>,
    ack: watch::Sender<Option<Arc<ConfirmedSet>>>,
}

impl Default for Publisher {
    fn default() -> Self {
        Self {
            binding: Arc::default(),
            cache: None,
            desired: watch::channel(None).0,
            ack: watch::channel(None).0,
        }
    }
}

impl Publisher {
    pub(crate) fn promotions(&self) -> Promotions {
        Promotions {
            desired: self.desired.clone(),
            binding: Arc::clone(&self.binding),
        }
    }

    /// Set once, before handing the preparer to the station owner. The
    /// dedicated control thread opens this leaf after configuration confirmation.
    pub(crate) fn set_cache(&mut self, cache: Option<std::path::PathBuf>) {
        self.cache = cache.map(Arc::from);
    }

    #[cfg(test)]
    pub(super) fn cache_for_test(&self) -> Option<Arc<Path>> {
        self.cache.clone()
    }

    #[cfg(test)]
    pub(crate) fn selected_for_test(&self) -> Option<Arc<ConfirmedSet>> {
        self.desired.borrow().clone()
    }

    pub(crate) fn publish(&self, set: Option<Arc<ConfirmedSet>>) {
        self.desired.send_replace(set);
    }

    pub(super) fn client(&self) -> Client {
        Client {
            desired: self.desired.subscribe(),
            ack: self.ack.subscribe(),
        }
    }

    pub(crate) fn start(&self, budget: Duration) -> io::Result<Connection> {
        #[cfg(test)]
        let start_pause = STARTUP_PAUSE.with(|slot| slot.borrow_mut().take());
        let desired = self.desired.subscribe();
        let (stop, mut stopping) = tokio::sync::oneshot::channel();
        let mut pump = ControlPump {
            binding: Arc::clone(&self.binding),
            cache: self.cache.clone(),
            update: 0,
            ack: self.ack.clone(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let task = std::thread::Builder::new()
            .name("rpt-speech-ctl".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some((entered, resume)) = start_pause {
                    let _ = entered.send(());
                    let _ = resume.recv_timeout(Duration::from_secs(5));
                }
                runtime.block_on(async {
                loop {
                    tokio::select! {
                        biased;
                        _ = &mut stopping => break,
                        _ = pump.one_connection(desired.clone(), Path::new(ENDPOINT), budget) => {}
                    }
                    // A missing companion must not spin or hold up confirmation.
                    tokio::select! {
                        _ = &mut stopping => break,
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                    }
                }
            });
            })?;
        Ok(Connection {
            stop: Some(stop),
            task: Some(task),
        })
    }
}

pub(crate) struct Connection {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<std::thread::JoinHandle<()>>,
}

impl Connection {
    pub(crate) fn request_stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }

    pub(crate) fn finished(&self) -> bool {
        self.task
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.request_stop();
        let _ = self.task.take().map(std::thread::JoinHandle::join);
    }
}

/// Only the control thread binds voice selectors. Clients read an already
/// acknowledged snapshot, and can never publish a choice on a job stream.
#[derive(Clone)]
pub(super) struct Client {
    desired: Selection,
    ack: Selection,
}

impl Client {
    /// A freshly confirmed station can make a request before its control
    /// connection has published the voice bindings. Wait only for this exact
    /// selection, before issuing any permit or sending any speech.
    pub(super) async fn foreground_offer(
        &self,
        owner: &OrdinaryMediaAuthority,
        selector: &Path,
        has_fallback: bool,
    ) -> Option<(OnAirScope, Uuid, Permit)> {
        // A caller with an authored tone or Morse alternative must be able to
        // hear it even while the speech control connection is unavailable.
        if has_fallback {
            return self.offer(owner, selector);
        }
        let mut seen = self.clone();
        let target = seen.desired.borrow_and_update().clone()?;
        tokio::select! {
            biased;
            _ = seen.desired.changed() => return None,
            ready = seen.ack.wait_for(|ack| {
                ack.as_ref().is_some_and(|set| Arc::ptr_eq(set, &target))
            }) => { ready.ok()?; }
        }
        seen.permit(owner, selector)
    }

    /// Take one view of both watch revisions. A withdrawal, including one
    /// followed by a new ACK of the same set, invalidates this attempt.
    pub(super) fn offer(
        &self,
        owner: &OrdinaryMediaAuthority,
        selector: &Path,
    ) -> Option<(OnAirScope, Uuid, Permit)> {
        let mut seen = self.clone();
        seen.desired.borrow_and_update();
        seen.ack.borrow_and_update();
        seen.permit(owner, selector)
    }

    fn permit(
        self,
        owner: &OrdinaryMediaAuthority,
        selector: &Path,
    ) -> Option<(OnAirScope, Uuid, Permit)> {
        let (scope, model) = may_offer(&self.desired, &self.ack, owner, selector)?;
        let permit = Permit {
            seen: self,
            owner: owner.clone(),
        };
        permit.current().then_some((scope, model, permit))
    }
}

/// Retained through the first PCM handoff only. An admitted local playback
/// tail is independent of later service or control-stream replacement.
pub(crate) struct Permit {
    seen: Client,
    owner: OrdinaryMediaAuthority,
}

impl Permit {
    pub(crate) fn current(&self) -> bool {
        self.owner.admits_new_work()
            && matches!(self.seen.desired.has_changed(), Ok(false))
            && matches!(self.seen.ack.has_changed(), Ok(false))
    }
}

/// The process owner retains one pump (and its serial) across reconnects.
struct ControlPump {
    binding: Arc<std::sync::Mutex<()>>,
    cache: Option<Arc<Path>>,
    update: u64,
    ack: watch::Sender<Option<Arc<ConfirmedSet>>>,
}

impl ControlPump {
    async fn one_connection(
        &mut self,
        mut desired: Selection,
        endpoint: &Path,
        budget: Duration,
    ) -> io::Result<()> {
        // Invalidate on every exit, including dropping the in-flight future.
        let _clear = ClearAcknowledgment(&self.ack);
        let mut set = loop {
            if let Some(set) = desired.borrow_and_update().clone() {
                break set;
            }
            desired.changed().await.map_err(|_| ErrorKind::BrokenPipe)?;
        };
        let mut checked = match self.cache.as_deref() {
            None => connect_speech_control(endpoint, budget).await?,
            Some(leaf) => {
                rptadv_media_ipc::connect_disk_speech_control(endpoint, budget, leaf).await?
            }
        };
        loop {
            self.ack.send_replace(None);
            if set.still_selected() {
                let bindings = {
                    let _guard = set
                        .voices
                        .get()
                        .is_none()
                        .then(|| self.binding.lock().unwrap_or_else(|e| e.into_inner()));
                    set.bindings()?
                };
                // First binding can wait for an upload. Skip any snapshot
                // superseded while waiting, before sending it to the service.
                #[cfg(test)]
                promotion_tests::after_binding();
                let latest = desired
                    .borrow_and_update()
                    .clone()
                    .ok_or(ErrorKind::BrokenPipe)?;
                if !Arc::ptr_eq(&set, &latest) || !set.still_selected() {
                    set = latest;
                    continue;
                }
                self.update = self.update.checked_add(1).ok_or(ErrorKind::InvalidData)?;
                send_on_air_snapshot(&mut checked, self.update, &set.rows, &bindings).await?;
                #[cfg(test)]
                promotion_tests::after_ack();
                let latest = desired.borrow();
                if latest
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &set))
                    && set.still_selected()
                {
                    self.ack.send_replace(Some(Arc::clone(&set)));
                }
            }

            tokio::select! {
                biased;
                _ = checked.interrupted() => return Err(ErrorKind::BrokenPipe.into()),
                changed = desired.changed() => changed.map_err(|_| ErrorKind::BrokenPipe)?,
            }
            self.ack.send_replace(None);
            set = desired
                .borrow_and_update()
                .clone()
                .ok_or(ErrorKind::BrokenPipe)?;
        }
    }
}

struct ClearAcknowledgment<'a>(&'a watch::Sender<Option<Arc<ConfirmedSet>>>);

impl Drop for ClearAcknowledgment<'_> {
    fn drop(&mut self) {
        self.0.send_replace(None);
    }
}

/// Recheck current desired set, exact acknowledged set and local authority
/// before starting each job and before accepting completed first PCM. This is
/// a Product fence, not a replacement for the on-wire companion lease.
pub(crate) fn may_offer(
    desired: &Selection,
    acknowledged: &Selection,
    owner: &OrdinaryMediaAuthority,
    selector: &Path,
) -> Option<(OnAirScope, Uuid)> {
    let desired = desired.borrow();
    let ack = acknowledged.borrow();
    let desired = desired.as_ref()?;
    let ack = ack.as_ref()?;
    if !Arc::ptr_eq(desired, ack) {
        return None;
    }
    let scope = row(owner)?;
    if !ack.rows.contains(&scope) {
        return None;
    }
    let selected = ack.voices.get()?.iter().find(|voice| {
        voice.port == scope.port && voice.selector.as_os_str() == selector.as_os_str()
    })?;
    Some((scope, selected.model))
}

impl Client {
    /// Observe the control ACK for this exact configuration. Re-ACK of a
    /// retained selection may mean the companion lost its in-memory cache.
    pub(super) fn acknowledged(
        &mut self,
        configuration: &Arc<RuntimeConfiguration>,
    ) -> Option<(Arc<ConfirmedSet>, bool)> {
        let desired = self.desired.borrow();
        let set = desired.as_ref()?;
        if !Arc::ptr_eq(&set.configuration, configuration) {
            return None;
        }
        let ack = self.ack.borrow_and_update();
        if !Arc::ptr_eq(set, ack.as_ref()?) {
            return None;
        }
        Some((Arc::clone(set), ack.has_changed()))
    }
}

impl ConfirmedSet {
    pub(super) fn origin(
        &self,
        port: rpt_advanced_core::config::resources::candidate::ResourceId,
    ) -> Option<&OrdinaryMediaAuthority> {
        self.authorities.iter().find(|owner| owner.port() == port)
    }
}

#[cfg(test)]
impl Publisher {
    pub(crate) fn permit_for_test(
        &self,
        owner: &OrdinaryMediaAuthority,
        selector: &Path,
    ) -> Option<Permit> {
        self.client()
            .offer(owner, selector)
            .map(|(_, _, permit)| permit)
    }

    pub(crate) fn acknowledge_for_test(&self, set: Option<Arc<ConfirmedSet>>) {
        self.ack.send_replace(set);
    }
}

#[cfg(test)]
#[path = "speech_promotion_tests.rs"]
mod promotion_tests;

#[cfg(test)]
impl Publisher {
    pub(crate) fn pause_next_start_for_test() -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (entered, ready) = std::sync::mpsc::sync_channel(1);
        let (resume, waiting) = std::sync::mpsc::sync_channel(1);
        STARTUP_PAUSE.with(|slot| {
            assert!(slot.borrow_mut().replace((entered, waiting)).is_none());
        });
        (ready, resume)
    }
}

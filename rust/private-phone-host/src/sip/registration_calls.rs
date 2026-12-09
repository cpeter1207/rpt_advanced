//! Call admission and retained product steps on the existing SIP reactor.
use super::{Command as OwnerCommand, Entry, Error, Reactor, Reply};
use crate::sip_provider::Call as Observation;
use crate::{
    accounts::Route as PreparedAccount,
    sip::call_media::{Media, Offer},
};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    net::SocketAddr,
    ops::Bound::{Excluded, Included, Unbounded},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::ThreadId,
};
use tokio::sync::{Notify, mpsc};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Key {
    account: String,
    generation: u64,
    call: u64,
}

#[derive(Clone)]
pub(crate) struct Client {
    #[cfg(test)]
    pub(crate) handoff_deferred: Arc<AtomicBool>,
    sender: mpsc::Sender<OwnerCommand>,
    pub(super) wake: Arc<Notify>,
    pub(super) owner: Arc<OnceLock<ThreadId>>,
}
impl Client {
    pub(super) fn new(sender: mpsc::Sender<OwnerCommand>) -> Self {
        Self {
            sender,
            #[cfg(test)]
            handoff_deferred: Arc::new(AtomicBool::new(false)),
            wake: Arc::new(Notify::new()),
            owner: Arc::new(OnceLock::new()),
        }
    }
    /// Start one exact outgoing call; local is the initiating controller binding.
    pub(crate) fn originate(
        &self,
        account: &PreparedAccount,
        local: &str,
        destination: String,
        jitter: Arc<crate::JitterProvider>,
        progress: Arc<crate::progress::Progress>,
    ) -> Result<Dial, Error> {
        if self
            .owner
            .get()
            .is_some_and(|owner| *owner == std::thread::current().id())
        {
            return Err(Error::Owner);
        }
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        let close = Arc::new(AtomicBool::new(false));
        let mut dial = Dial {
            result,
            pending: Some(OwnerCommand::Call(Command::Originate(
                account.account.account_id().to_string(),
                account.generation(),
                local.to_owned(),
                destination,
                jitter,
                progress,
                Arc::clone(&close),
                reply,
            ))),
            close,
            client: self.clone(),
            finished: false,
        };
        dial.submit()?;
        Ok(dial)
    }

    fn request<T>(&self, command: impl FnOnce(Reply<T>) -> Command) -> Result<T, Error> {
        if self
            .owner
            .get()
            .is_some_and(|owner| *owner == std::thread::current().id())
        {
            return Err(Error::Owner);
        }
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        self.sender
            .blocking_send(OwnerCommand::Call(command(reply)))
            .map_err(|_| Error::Owner)?;
        result.recv().map_err(|_| Error::Owner)?
    }
}

/// A unique pending originator claim; dropping it cancels only that exact call.
pub(crate) struct Dial {
    result: std::sync::mpsc::Receiver<Result<Handle, Error>>,
    pending: Option<OwnerCommand>,
    close: Arc<AtomicBool>,
    client: Client,
    finished: bool,
}
impl Dial {
    /// Retain a refused command locally; never block cancellation on queue space.
    fn submit(&mut self) -> Result<(), Error> {
        if let Some(command) = self.pending.take() {
            match self.client.sender.try_send(command) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(command)) => self.pending = Some(command),
                Err(mpsc::error::TrySendError::Closed(_)) => return Err(Error::Owner),
            }
        }
        Ok(())
    }
    pub(crate) fn try_complete(&mut self) -> Result<Option<Handle>, Error> {
        if self.finished {
            return Err(Error::Call);
        }
        self.submit()?;
        match self.result.try_recv() {
            Ok(result) => {
                self.finished = true;
                result.map(Some)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.finished = true;
                Err(Error::Owner)
            }
        }
    }
}
impl Drop for Dial {
    fn drop(&mut self) {
        if !self.finished {
            self.close.store(true, Ordering::Release);
            self.client.wake.notify_one();
        }
    }
}

/// Check that the foreground still owns this outgoing attempt.
fn require_dial_open(close: &AtomicBool) -> Result<(), Error> {
    if close.load(Ordering::Acquire) {
        Err(Error::Call)
    } else {
        Ok(())
    }
}

/// Match the provider-observed socket to the selected registration route.
fn require_route_source(
    observation: &Observation,
    expected: SocketAddr,
) -> Result<SocketAddr, Error> {
    let source = observation.source()?;
    if source != expected {
        Err(Error::Call)
    } else {
        Ok(source)
    }
}

fn observed_final_status(call: &Observation) -> u32 {
    if call.state == 2 && (200..300).contains(&call.sip_status) {
        call.sip_status
    } else {
        call.invite_failure_status
    }
}

fn require_current_outgoing_answer(
    retiring: bool,
    closed: &AtomicBool,
    observation: &Observation,
) -> Result<(), Error> {
    if retiring
        || closed.load(Ordering::Acquire)
        || observation.state != 2
        || observation.direction != 1
    {
        return Err(Error::Call);
    }
    Ok(())
}

fn native_call_can_end(state: u32, owner_stopped: bool) -> bool {
    state < 4 && !owner_stopped
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Incoming,
    Outgoing,
}

/// One foreground receipt; dropping an unconsumed receipt closes that exact call.
pub(crate) struct Receipt {
    pub(crate) account: Arc<PreparedAccount>,
    key: Key,
    close: Arc<AtomicBool>,
    client: Client,
    consumed: bool,
}
impl Receipt {
    pub(crate) fn prepare(mut self, jitter: Arc<crate::JitterProvider>) -> Result<Handle, Error> {
        let remote = format!("{:016x}{:016x}", self.key.generation, self.key.call);
        let result = self
            .client
            .request(|reply| Command::Prepare(self.key.clone(), jitter, remote, reply));
        self.consumed = result.is_ok();
        result
    }
}
impl Drop for Receipt {
    fn drop(&mut self) {
        if !self.consumed {
            self.close.store(true, Ordering::Release);
            self.client.wake.notify_one();
        }
    }
}

/// Immutable identity plus separately locked media; no borrow is held across product step.
pub(crate) struct Shared {
    key: Key,
    pub(crate) account: String,
    pub(crate) local: String,
    pub(crate) remote: String,
    pub(crate) source: std::net::SocketAddr,
    pub(crate) media: Mutex<Media>,
    pub(crate) digit_capabilities: u32,
    pub(crate) pcm_rate: u32,
    pub(crate) direction: Direction,
    state: AtomicU32,
    deadline: Mutex<Option<std::time::Instant>>,
    close: Arc<AtomicBool>,
    stopped: AtomicBool,
    client: Client,
}
impl Shared {
    pub(crate) fn generations(&self) -> (u64, u64) {
        (self.key.generation, self.key.call)
    }
    pub(crate) fn live(&self) -> bool {
        self.state.load(Ordering::Acquire) < 4 && !self.close.load(Ordering::Acquire)
    }
    pub(crate) fn established(&self) -> bool {
        self.state.load(Ordering::Acquire) == 3 && self.live()
    }
    pub(crate) fn wake(&self) {
        self.client.wake.notify_one();
    }
    pub(crate) fn set_deadline(&self, after: u64) -> Result<(), Error> {
        let next = if after == u64::MAX {
            None
        } else {
            Some(
                std::time::Instant::now()
                    .checked_add(std::time::Duration::from_nanos(after))
                    .ok_or(Error::Call)?,
            )
        };
        *self.deadline.lock().map_err(|_| Error::Owner)? = next;
        if self.client.owner.get() != Some(&std::thread::current().id()) {
            self.wake();
        }
        Ok(())
    }
    pub(crate) fn answer(&self) -> Result<(), Error> {
        if self.direction != Direction::Incoming {
            return Err(Error::Call);
        }
        self.client
            .request(|reply| Command::Answer(self.key.clone(), reply))
    }
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wake();
    }
    pub(crate) fn end(&self) {
        self.close.store(true, Ordering::Release);
        self.wake();
    }
}

/// Unique product-owned handle; its drop requests signaling retirement.
pub(crate) struct Handle {
    pub(crate) shared: Arc<Shared>,
}
impl Handle {
    pub(crate) fn attach(
        &self,
        step: unsafe extern "C" fn(*mut c_void) -> i32,
        context: *mut c_void,
    ) -> Result<Registration, Error> {
        self.shared.client.request(|reply| {
            Command::Attach(
                self.shared.key.clone(),
                Step {
                    callback: step,
                    context: context as usize,
                },
                reply,
            )
        })?;
        Ok(Registration(Arc::clone(&self.shared)))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.end();
    }
}

pub(crate) struct Registration(pub(crate) Arc<Shared>);
impl Drop for Registration {
    fn drop(&mut self) {
        self.0.stop();
        // Closing the receiver occurs only after the reactor cleared all callbacks.
        let _ = self
            .0
            .client
            .request(|reply| Command::Detach(self.0.key.clone(), reply));
    }
}

pub(super) struct Step {
    callback: unsafe extern "C" fn(*mut c_void) -> i32,
    context: usize,
}
pub(super) enum Command {
    Originate(
        String,
        u64,
        String,
        String,
        Arc<crate::JitterProvider>,
        Arc<crate::progress::Progress>,
        Arc<AtomicBool>,
        Reply<Handle>,
    ),
    Prepare(Key, Arc<crate::JitterProvider>, String, Reply<Handle>),
    Answer(Key, Reply<()>),
    Attach(Key, Step, Reply<()>),
    Detach(Key, Reply<()>),
}
struct Outgoing {
    local: String,
    offer: Option<Offer>,
    early: Option<Media>,
    progress: Arc<crate::progress::Progress>,
    first_answer: Option<crate::sip::media::MediaDescription>,
    jitter: Arc<crate::JitterProvider>,
    reply: Reply<Handle>,
}
pub(super) struct Slot {
    outgoing: Option<Outgoing>,
    observation: Observation,
    close: Arc<AtomicBool>,
    dispatched: bool,
    shared: Option<Arc<Shared>>,
    step: Option<Step>,
}
impl Slot {
    fn awaiting_handoff(&self, retiring: bool) -> bool {
        !self.dispatched
            && !self.close.load(Ordering::Acquire)
            && !retiring
            && self.observation.state == 1
            && self.observation.direction == 0
    }

    pub(super) fn set_delays(&self, delays_ms: [u32; 3]) -> Result<(), Error> {
        if let Some(shared) = &self.shared {
            shared
                .media
                .lock()
                .map_err(|_| Error::Owner)?
                .set_delays(delays_ms)
                .map_err(|_| Error::Call)?;
        }
        Ok(())
    }
    fn state(&mut self, observation: Observation) {
        if let Some(shared) = &self.shared {
            shared.state.store(observation.state, Ordering::Release);
        }
        self.observation = observation;
    }
    fn stop(&mut self) {
        self.step = None;
        if let Some(shared) = &self.shared {
            shared.stop();
        }
    }
}
// A service turn bounds reactor work per account. It never limits admission.
pub(super) const SERVICE_BATCH: usize = 8;

impl Entry {
    pub(super) fn blocks_outgoing_answer(&self) -> bool {
        self.retiring || self.done || self.last.state != 2
    }

    pub(super) fn next_call_batch(&mut self, restart: bool) -> bool {
        if restart {
            self.batch_cursor = 0;
        }
        if restart || self.done {
            self.batch_through = self.calls.last_key_value().map_or(0, |(token, _)| *token);
        }
        self.call_batch.fill(0);
        if self.batch_cursor >= self.batch_through {
            return false;
        }
        let pending = self
            .calls
            .range((Excluded(self.batch_cursor), Included(self.batch_through)));
        let mut pending = pending.map(|(token, _)| *token);
        for token in &mut self.call_batch {
            let Some(next) = pending.next() else { break };
            *token = next;
            self.batch_cursor = next;
        }
        if pending.next().is_some() {
            return true;
        }
        self.batch_cursor = self.batch_through;
        false
    }

    pub(super) fn collect_calls(&mut self) -> Result<(), Error> {
        while let Some(call) = self.account.next_call()? {
            let token = call.call;
            let terminal = call.state == 5;
            if let Some(slot) = self.calls.get_mut(&token) {
                if let Some(dial) = &mut slot.outgoing
                    && !call.offer().is_empty()
                {
                    // Read while this exact native FIFO record is current. A bad envelope
                    // retires only this attempt, even if its final answer already coalesced.
                    let first = self
                        .account
                        .first_provisional(token)
                        .map_err(|_| Error::Call)
                        .and_then(|early| {
                            early
                                .map(|early| {
                                    require_route_source(&early, self.settings.remote())?;
                                    crate::sip::media::MediaDescription::parse_answer(early.offer())
                                        .map_err(|_| Error::Call)
                                })
                                .transpose()
                        });
                    match first {
                        Ok(description) => dial.first_answer = description,
                        Err(_) => slot.close.store(true, Ordering::Release),
                    }
                }
                if let Some(dial) = &slot.outgoing {
                    dial.progress.observe(
                        call.alerting_seen != 0,
                        call.state != 1,
                        observed_final_status(&call),
                    );
                }
                slot.state(call);
            } else if !terminal {
                self.calls.insert(
                    token,
                    Slot {
                        outgoing: None,
                        observation: call,
                        close: Arc::new(AtomicBool::new(false)),
                        dispatched: false,
                        shared: None,
                        step: None,
                    },
                );
            } else {
                self.account.release_call(token)?;
            }
            // Keep tracked terminal leases until their product callback is quiescent.
        }
        Ok(())
    }
    pub(super) fn retire_calls(&mut self) {
        for (token, slot) in &mut self.calls {
            slot.close.store(true, Ordering::Release);
            if let Some(shared) = &slot.shared {
                shared.state.store(4, Ordering::Release);
            }
            if slot.observation.state < 4 {
                let _ = self.account.hangup_call(*token);
            }
        }
    }
    pub(super) fn stop_callbacks(&mut self) {
        for slot in self.calls.values_mut() {
            slot.stop();
        }
    }
}
impl Reactor {
    pub(super) fn earliest_call_deadline(&self) -> Option<std::time::Instant> {
        self.active
            .values()
            .chain(&self.retiring)
            .filter_map(|owner| {
                let entry = owner.borrow();
                entry
                    .calls
                    .values()
                    .filter_map(|slot| {
                        slot.step.as_ref()?;
                        let shared = slot.shared.as_ref()?;
                        *shared.deadline.lock().ok()?
                    })
                    .min()
            })
            .min()
    }
    pub(super) fn service_calls(&mut self) {
        self.service_calls_with_release(crate::sip_provider::Account::release_call);
    }

    fn service_calls_with_release(
        &mut self,
        mut release: impl FnMut(
            &crate::sip_provider::Account,
            u64,
        ) -> Result<(), crate::sip_provider::Error>,
    ) {
        // Start after the last accepted account so a full handoff cannot starve another account.
        let after = self.last_incoming_account.clone();
        let active = self
            .active
            .range::<String, _>((Excluded(&after), Unbounded))
            .chain(
                self.active
                    .range::<String, _>((Unbounded, Included(&after))),
            )
            .map(|(_, owner)| owner);
        let mut handoff_full = false;
        for owner in active.chain(&self.retiring) {
            let account = Arc::clone(&owner.borrow().settings);
            let generation = account.generation();
            let id = account.account.account_id().to_string();
            let batch = owner.borrow().call_batch;
            let mut callbacks: [_; SERVICE_BATCH] = std::array::from_fn(|_| None);
            {
                let mut entry = owner.borrow_mut();
                let done = entry.done;
                // Account::status checks the immutable generation used to open this entry.
                let registered = entry.last.state == 2;
                let retiring = entry.retiring || done;
                let Entry {
                    account: native,
                    calls,
                    ..
                } = &mut *entry;
                for (index, token) in batch
                    .iter()
                    .enumerate()
                    .take_while(|(_, token)| **token != 0)
                {
                    let slot = calls.get_mut(token).expect("current service batch");
                    if slot.close.load(Ordering::Acquire)
                        && native_call_can_end(slot.observation.state, done)
                    {
                        let _ = native.hangup_call(*token);
                    }
                    if slot.awaiting_handoff(retiring) {
                        if !registered
                            || require_route_source(&slot.observation, account.remote()).is_err()
                        {
                            slot.dispatched = true;
                            slot.close.store(true, Ordering::Release);
                            let _ = native.respond_call(*token, 403, &[]);
                            continue;
                        }
                        if handoff_full {
                            #[cfg(test)]
                            self.calls.handoff_deferred.store(true, Ordering::Release);
                            continue;
                        }
                        let receipt = Receipt {
                            account: Arc::clone(&account),
                            key: Key {
                                account: id.clone(),
                                generation,
                                call: *token,
                            },
                            close: Arc::clone(&slot.close),
                            client: self.calls.clone(),
                            consumed: false,
                        };
                        match self.incoming.try_send(receipt) {
                            Ok(()) => {
                                slot.dispatched = true;
                                self.last_incoming_account.clone_from(&id);
                            }
                            Err(std::sync::mpsc::TrySendError::Full(mut receipt)) => {
                                // Keep the exact offer in its slot for the next handoff.
                                receipt.consumed = true;
                                handoff_full = true;
                            }
                            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                                slot.dispatched = true; // Dropping the receipt requests close.
                            }
                        }
                    }
                    if let (Some(shared), Some(step)) = (&slot.shared, &slot.step) {
                        if let Ok(mut deadline) = shared.deadline.lock()
                            && deadline.is_some_and(|t| t <= std::time::Instant::now())
                        {
                            *deadline = None;
                        }
                        if shared.stopped.load(Ordering::Acquire) {
                            slot.step = None;
                        } else if slot.observation.state >= 3
                            || shared.close.load(Ordering::Acquire)
                        {
                            // A host close must retire the product even before ACK
                            // or when native signaling cannot emit its terminal event.
                            callbacks[index] =
                                Some((Arc::clone(shared), step.callback, step.context));
                        }
                    }
                }
            }
            // No account, peer or media borrow/lock survives into the product callback.
            for (shared, callback, context) in callbacks.into_iter().flatten() {
                if !shared.stopped.load(Ordering::Acquire)
                    && unsafe { callback(context as *mut c_void) } != 0
                {
                    shared.stop();
                    shared.end();
                }
            }
            {
                let mut entry = owner.borrow_mut();
                let done = entry.done;
                let Entry {
                    calls,
                    account: native,
                    ..
                } = &mut *entry;
                for token in batch.into_iter().take_while(|token| *token != 0) {
                    let slot = calls.get(&token).expect("current service batch");
                    if slot.observation.state != 5 || slot.step.is_some() {
                        continue;
                    }
                    if !done && release(native, token).is_err() {
                        continue;
                    }
                    if let Some(shared) = &slot.shared {
                        let observation = shared
                            .media
                            .lock()
                            .or(Err("media owner unavailable for observation"))
                            .and_then(|media| {
                                media.observe().or(Err("playout observation unavailable"))
                            });
                        match observation {
                            Ok(observation) => eprintln!(
                                "phone SIP playout: jitter={:?} decode_recovery_frames={} native_plc_frames={} fallback_frames={}",
                                observation.jitter,
                                observation.decode_recovery_frames,
                                observation.native_plc_frames,
                                observation.fallback_frames
                            ),
                            Err(reason) => eprintln!("phone SIP: {reason}"),
                        }
                    }
                    calls.remove(&token);
                }
            }
        }
    }
    /// Complete ready calls on the same serial reactor, keeping each native owner independent.
    /// No RefCell or media borrow is retained across endpoint preparation.
    pub(super) async fn service_outgoing(&mut self) {
        for owner in self.active.values().chain(&self.retiring) {
            let batch = owner.borrow().call_batch;
            for token in batch.into_iter().take_while(|token| *token != 0) {
                let (outgoing, observation, closed, retiring, account, delays_ms) = {
                    let mut entry = owner.borrow_mut();
                    let retiring = entry.blocks_outgoing_answer();
                    let account = Arc::clone(&entry.settings);
                    let delays_ms = entry.delays_ms;
                    let slot = entry.calls.get_mut(&token).expect("retained outgoing slot");
                    if slot.observation.state == 1
                        && !slot.close.load(Ordering::Acquire)
                        && !retiring
                        && slot
                            .outgoing
                            .as_ref()
                            .is_none_or(|dial| dial.first_answer.is_none())
                    {
                        continue;
                    }
                    let Some(outgoing) = slot.outgoing.take() else {
                        continue;
                    };
                    (
                        outgoing,
                        slot.observation.clone(),
                        Arc::clone(&slot.close),
                        retiring,
                        account,
                        delays_ms,
                    )
                };
                let mut outgoing = outgoing;
                if observation.state == 1 && !retiring && !closed.load(Ordering::Acquire) {
                    let prepared = async {
                        if outgoing.early.is_none() {
                            let first = outgoing.first_answer.clone().ok_or(Error::Call)?;
                            let offer = outgoing.offer.take().ok_or(Error::Call)?;
                            outgoing.early = Some(
                                offer
                                    .accept_description(
                                        first,
                                        Arc::clone(&outgoing.jitter),
                                        delays_ms,
                                    )
                                    .await
                                    .map_err(|_| Error::Call)?,
                            );
                        }
                        let early = outgoing.early.as_mut().ok_or(Error::Call)?;
                        early.set_delays(delays_ms).map_err(|_| Error::Call)?;
                        early
                            .read_progress(&outgoing.progress)
                            .map_err(|_| Error::Call)
                    }
                    .await;
                    if prepared.is_ok() {
                        owner
                            .borrow_mut()
                            .calls
                            .get_mut(&token)
                            .expect("current provisional call")
                            .outgoing = Some(outgoing);
                        continue;
                    }
                    closed.store(true, Ordering::Release);
                }
                outgoing
                    .progress
                    .observe(false, true, observation.invite_failure_status);
                let Outgoing {
                    local,
                    offer,
                    first_answer,
                    early,
                    progress: _,
                    jitter,
                    reply,
                } = outgoing;
                let result = async {
                    require_current_outgoing_answer(retiring, &closed, &observation)?;
                    let media = if let Some(mut media) = early {
                        let answer =
                            crate::sip::media::MediaDescription::parse_answer(observation.offer())
                                .map_err(|_| Error::Call)?;
                        if Some(&answer) != first_answer.as_ref() {
                            return Err(Error::Call);
                        }
                        media.finish_provisional().map_err(|_| Error::Call)?;
                        media
                    } else {
                        offer
                            .ok_or(Error::Call)?
                            .accept(
                                observation.offer(),
                                first_answer.as_ref(),
                                jitter,
                                delays_ms,
                            )
                            .await
                            .map_err(|_| Error::Call)?
                    };
                    // The serial reactor owns the registration snapshot throughout preparation.
                    require_dial_open(&closed)?;
                    let source = require_route_source(&observation, account.remote())?;
                    let mut entry = owner.borrow_mut();
                    entry.account.acknowledge_call(token)?;
                    let id = account.account.account_id().to_string();
                    let shared = Arc::new(Shared {
                        key: Key {
                            account: id.clone(),
                            generation: account.generation(),
                            call: token,
                        },
                        account: id,
                        local,
                        remote: format!("{:016x}{token:016x}", account.generation()),
                        source,
                        digit_capabilities: media.digit_capabilities,
                        pcm_rate: media.pcm_rate(),
                        direction: Direction::Outgoing,
                        media: Mutex::new(media),
                        // ACK was submitted. The next native observation alone confirms ready.
                        state: AtomicU32::new(observation.state),
                        deadline: Mutex::new(None),
                        close: Arc::clone(&closed),
                        stopped: AtomicBool::new(false),
                        client: self.calls.clone(),
                    });
                    entry
                        .calls
                        .get_mut(&token)
                        .expect("retained outgoing slot")
                        .shared = Some(Arc::clone(&shared));
                    Ok(Handle { shared })
                }
                .await;
                if result.is_err() {
                    closed.store(true, Ordering::Release);
                    if native_call_can_end(observation.state, owner.borrow().done) {
                        let _ = owner.borrow().account.hangup_call(token);
                    }
                }
                let _ = reply.send(result);
            }
        }
    }
    fn call_owner(&self, key: &Key) -> Result<super::Owner, Error> {
        self.active
            .values()
            .chain(&self.retiring)
            .find(|entry| {
                let entry = entry.borrow();
                entry.settings.account.account_id().to_string() == key.account
                    && entry.settings.generation() == key.generation
            })
            .cloned()
            .ok_or(Error::Call)
    }
    pub(super) async fn call_command(&mut self, command: Command) {
        match command {
            Command::Originate(
                id,
                generation,
                local,
                destination,
                jitter,
                progress,
                close,
                reply,
            ) => {
                let result = async {
                    require_dial_open(&close)?;
                    let owner = self.active.get(&id).cloned().ok_or(Error::Call)?;
                    let route = {
                        let entry = owner.borrow();
                        if entry.done
                            || entry.settings.generation() != generation
                            || entry.last.state != 2
                        {
                            return Err(Error::Call);
                        }
                        entry.settings.remote()
                    };
                    let offer = Offer::new(route, generation, Arc::clone(&self.catalog))
                        .await
                        .map_err(|_| Error::Call)?;
                    require_dial_open(&close)?;
                    let token = owner
                        .borrow_mut()
                        .account
                        .originate_call(&destination, offer.description())?;
                    Ok((owner, offer, token))
                }
                .await;
                match result {
                    Ok((owner, offer, token)) => {
                        let mut observation = Observation::default();
                        observation.generation = generation;
                        observation.call = token;
                        observation.state = 1;
                        observation.direction = 1;
                        owner.borrow_mut().calls.insert(
                            token,
                            Slot {
                                outgoing: Some(Outgoing {
                                    local,
                                    offer: Some(offer),
                                    early: None,
                                    progress,
                                    first_answer: None,
                                    jitter,
                                    reply,
                                }),
                                observation,
                                close,
                                dispatched: true,
                                shared: None,
                                step: None,
                            },
                        );
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Command::Prepare(key, jitter, remote, reply) => {
                let result = async {
                    let owner = self.call_owner(&key)?;
                    let (offer, delays_ms) = {
                        let entry = owner.borrow();
                        let slot = entry.calls.get(&key.call).ok_or(Error::Call)?;
                        if entry.retiring
                            || entry.last.state != 2
                            || require_route_source(&slot.observation, entry.settings.remote())
                                .is_err()
                            || slot.observation.direction != 0
                            || slot.observation.state != 1
                            || slot.shared.is_some()
                            || slot.close.load(Ordering::Acquire)
                        {
                            return Err(Error::Call);
                        }
                        (slot.observation.offer().to_vec(), entry.delays_ms)
                    };
                    let media = Media::new(&offer, key.call, jitter, delays_ms, &self.catalog)
                        .await
                        .map_err(|_| Error::Call)?;
                    let mut entry = owner.borrow_mut();
                    let local = entry.settings.account.port_id().to_string();
                    let slot = entry.calls.get_mut(&key.call).ok_or(Error::Call)?;
                    let shared = Arc::new(Shared {
                        key: key.clone(),
                        account: key.account.clone(),
                        local,
                        remote,
                        source: slot.observation.source()?,
                        digit_capabilities: media.digit_capabilities,
                        pcm_rate: media.pcm_rate(),
                        direction: Direction::Incoming,
                        media: Mutex::new(media),
                        state: AtomicU32::new(slot.observation.state),
                        deadline: Mutex::new(None),
                        close: Arc::clone(&slot.close),
                        stopped: AtomicBool::new(false),
                        client: self.calls.clone(),
                    });
                    slot.shared = Some(Arc::clone(&shared));
                    Ok(Handle { shared })
                }
                .await;
                let _ = reply.send(result);
            }
            Command::Answer(key, reply) => {
                let result = (|| {
                    let owner = self.call_owner(&key)?;
                    let entry = owner.borrow();
                    let slot = entry.calls.get(&key.call).ok_or(Error::Call)?;
                    let shared = slot.shared.as_ref().ok_or(Error::Call)?;
                    if entry.retiring || !shared.live() {
                        return Err(Error::Call);
                    }
                    let media = shared.media.lock().map_err(|_| Error::Call)?;
                    entry.account.respond_call(key.call, 200, media.answer())?;
                    Ok(())
                })();
                let _ = reply.send(result);
            }
            Command::Attach(key, step, reply) => {
                let result = (|| {
                    let owner = self.call_owner(&key)?;
                    let mut entry = owner.borrow_mut();
                    let slot = entry.calls.get_mut(&key.call).ok_or(Error::Call)?;
                    let shared = slot.shared.as_ref().ok_or(Error::Call)?;
                    if !shared.live()
                        || slot.step.is_some()
                        || shared.stopped.load(Ordering::Acquire)
                    {
                        return Err(Error::Call);
                    }
                    slot.step = Some(step);
                    Ok(())
                })();
                let _ = reply.send(result);
            }
            Command::Detach(key, reply) => {
                if let Ok(owner) = self.call_owner(&key) {
                    if let Some(slot) = owner.borrow_mut().calls.get_mut(&key.call) {
                        slot.stop();
                    }
                }
                let _ = reply.send(Ok(()));
            }
        }
    }
}
pub(super) fn empty() -> BTreeMap<u64, Slot> {
    BTreeMap::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        sip::route_tests::{invite, provider, route, socket, wait_for},
        sip_provider::Error as ProviderError,
        test_sip_registrar as registrar,
    };
    use std::{io::ErrorKind, time::Instant};

    #[test]
    fn pending_dial_survives_queue_pressure_and_can_be_cancelled() {
        let upstream = socket();
        let route = route(&upstream, 4, 7);
        let path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The test harness provides the pinned jitter adapter.
        let jitter = unsafe { crate::JitterProvider::load(std::path::Path::new(&path)) }.unwrap();
        let (sender, mut owner) = mpsc::channel(1);
        let client = Client::new(sender.clone());
        let destination = format!("sip:742@{}", route.remote());
        let originate = || {
            client.originate(
                &route,
                "fixture-radio",
                destination.clone(),
                Arc::clone(&jitter),
                Arc::default(),
            )
        };
        assert!(sender.try_send(OwnerCommand::Stop).is_ok());
        let mut dial = originate().unwrap();
        assert!(matches!(dial.try_complete(), Ok(None)));
        assert!(matches!(owner.try_recv(), Ok(OwnerCommand::Stop)));
        assert!(matches!(dial.try_complete(), Ok(None)));
        let Ok(OwnerCommand::Call(Command::Originate(
            account,
            generation,
            local,
            target,
            _,
            _,
            close,
            reply,
        ))) = owner.try_recv()
        else {
            panic!("expected the pending original SIP dial");
        };
        assert_eq!(account, route.account.account_id().to_string());
        assert_eq!(generation, route.generation());
        assert_eq!(local, "fixture-radio");
        assert_eq!(target, destination);
        assert!(!close.load(Ordering::Acquire));
        drop(reply);
        assert!(matches!(dial.try_complete(), Err(Error::Owner)));
        assert!(matches!(dial.try_complete(), Err(Error::Call)));

        let cancelling = originate().unwrap();
        let close = Arc::clone(&cancelling.close);
        drop(cancelling);
        assert!(close.load(Ordering::Acquire));
        let Ok(OwnerCommand::Call(Command::Originate(_, _, _, _, _, _, signal, _))) =
            owner.try_recv()
        else {
            panic!("expected the independently submitted SIP dial");
        };
        assert!(Arc::ptr_eq(&signal, &close));
        drop(owner);
        assert!(matches!(originate(), Err(Error::Owner)));
        client.owner.set(std::thread::current().id()).unwrap();
        assert!(matches!(originate(), Err(Error::Owner)));
    }

    #[test]
    fn a_withdrawn_sip_receipt_consumer_rejects_its_call_and_releases_the_native_token() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (commands, mut pending_commands) = mpsc::channel(1);
        let (incoming, receipts) = std::sync::mpsc::sync_channel(1);
        let mut reactor = Reactor::new(
            provider(),
            Client::new(commands),
            incoming,
            Arc::new(crate::sip::codec::load_catalog().unwrap()),
        );
        let registrar = socket();
        registrar.set_nonblocking(true).unwrap();
        let row = route(&registrar, 3, 7);
        let account = row.account.account_id().to_string();
        reactor.apply(vec![Arc::clone(&row)]).unwrap();
        let owner = reactor.active[&account].clone();
        let mut wire = [0; 8192];
        let mut receive = || match registrar::receive_register(&registrar, &mut wire) {
            Ok(packet) => Some(packet),
            Err(error) if error.kind() == ErrorKind::WouldBlock => None,
            Err(error) => panic!("unexpected SIP fixture receive: {error}"),
        };
        let (request, contact) = wait_for("registration did not start", || {
            runtime.block_on(reactor.service());
            receive()
        });
        assert!(request.starts_with("REGISTER "));
        registrar
            .send_to(registrar::response(&request, 401, true).as_bytes(), contact)
            .unwrap();
        let (request, source) = wait_for("registrar did not receive Digest retry", || {
            runtime.block_on(reactor.service());
            receive()
        });
        assert_eq!(source, contact);
        assert!(registrar::header(&request, "Authorization").contains("username=\"desk\""));
        registrar
            .send_to(
                registrar::response(&request, 200, false).as_bytes(),
                contact,
            )
            .unwrap();
        wait_for("registration never became active", || {
            runtime.block_on(reactor.service());
            (owner.borrow().last.state == 2).then_some(())
        });

        let jitter_path = std::env::var_os("RPTADV_JITTER_TEST_PROVIDER")
            .unwrap_or_else(|| "librptadv_jitter_adapter.so.1".into());
        // SAFETY: The loopback fixture provisions the released jitter adapter.
        let jitter =
            unsafe { crate::JitterProvider::load(std::path::Path::new(&jitter_path)) }.unwrap();
        let client = reactor.calls.clone();
        let mut queue_dial = |extension| {
            let dial = client
                .originate(
                    &row,
                    "fixture-radio",
                    format!("sip:{extension}@{}", row.remote()),
                    Arc::clone(&jitter),
                    Arc::default(),
                )
                .unwrap();
            let Ok(OwnerCommand::Call(command)) = pending_commands.try_recv() else {
                panic!("expected the foreground's SIP dial command");
            };
            (dial, command)
        };

        let (queued, command) = queue_dial("741");
        let close = Arc::clone(&queued.close);
        // Complete ordinary media preparation before the foreground drops its dial.
        let offer = runtime
            .block_on(Offer::new(
                row.remote(),
                row.generation(),
                Arc::clone(&reactor.catalog),
            ))
            .unwrap();
        assert_eq!(require_dial_open(&close), Ok(()));
        drop(queued);
        assert_eq!(require_dial_open(&close), Err(Error::Call));
        drop(offer);
        runtime.block_on(reactor.call_command(command));
        assert!(owner.borrow().calls.is_empty());

        let (active, command) = queue_dial("742");
        runtime.block_on(reactor.call_command(command));
        let token = *owner.borrow().calls.first_key_value().unwrap().0;
        let (outgoing, source) = wait_for("the second SIP attempt did not send INVITE", || {
            runtime.block_on(reactor.service());
            receive()
        });
        assert_eq!(source, contact);
        assert!(outgoing.starts_with("INVITE sip:742@"));
        let call_id = registrar::header(&outgoing, "Call-ID");
        registrar
            .send_to(
                registrar::response(&outgoing, 180, false).as_bytes(),
                contact,
            )
            .unwrap();
        wait_for("the native SIP attempt never observed ringing", || {
            runtime.block_on(reactor.service());
            (owner.borrow().calls[&token].observation.alerting_seen != 0).then_some(())
        });
        {
            let entry = owner.borrow();
            let ringing = &entry.calls[&token].observation;
            assert!(ringing.offer().is_empty());
            assert_eq!(observed_final_status(ringing), 0);
            // A status outside a successful final response cannot establish the leg.
            let mut failed = ringing.clone();
            failed.state = 2;
            failed.sip_status = 180;
            failed.invite_failure_status = 488;
            assert_eq!(observed_final_status(&failed), 488);
            let mut answer = ringing.clone();
            answer.state = 2;
            answer.sip_status = 200;
            answer.direction = 1;
            let open = AtomicBool::new(false);
            assert_eq!(
                require_current_outgoing_answer(false, &open, &answer),
                Ok(())
            );
            assert_eq!(
                require_current_outgoing_answer(true, &open, &answer),
                Err(Error::Call)
            );
            answer.direction = 0;
            assert_eq!(
                require_current_outgoing_answer(false, &open, &answer),
                Err(Error::Call)
            );
            assert!(native_call_can_end(answer.state, false));
            assert!(!native_call_can_end(answer.state, true));
            assert!(!native_call_can_end(5, false));
            assert_eq!(
                require_route_source(ringing, row.remote()),
                Err(Error::Provider(ProviderError::Contract))
            );
        }

        // Once origination has started, dropping its claim must retire the wire dialog.
        drop(active);
        let mut receive_dialog = |kind: &str| {
            wait_for(kind, || {
                runtime.block_on(reactor.service());
                let (packet, source) = receive()?;
                assert_eq!(source, contact);
                assert_eq!(registrar::header(&packet, "Call-ID"), call_id);
                (packet.starts_with(kind)).then_some(packet)
            })
        };
        let cancel = receive_dialog("CANCEL ");
        for (request, status) in [(&cancel, 200), (&outgoing, 487)] {
            registrar
                .send_to(
                    registrar::response(request, status, false).as_bytes(),
                    contact,
                )
                .unwrap();
        }
        receive_dialog("ACK ");
        wait_for(
            "the cancelled outgoing SIP token remained in the owner",
            || {
                runtime.block_on(reactor.service());
                owner.borrow().calls.is_empty().then_some(())
            },
        );
        assert_eq!(owner.borrow().last.state, 2);

        let port = registrar.local_addr().unwrap().port();
        let send_invite_transaction = |method: &str, to: &str, id: &str| {
            let request = format!(
                "{method} sip:desk@{contact} SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:{port};branch=z9hG4bK-{id};rport\r\nMax-Forwards: 70\r\nFrom: <sip:caller@fixture.invalid>;tag=caller-{id}\r\nTo: {to}\r\nCall-ID: phone-{id}@fixture.invalid\r\nCSeq: 1 {method}\r\nContent-Length: 0\r\n\r\n"
            );
            registrar.send_to(request.as_bytes(), contact).unwrap();
        };
        let ack_invite = |packet: &str, id: &str| {
            send_invite_transaction("ACK", registrar::header(packet, "To"), id);
        };

        let prepared_id = "single-prepared-owner";
        invite(&registrar, contact, prepared_id);
        let receipt = wait_for("the incoming offer did not reach the foreground", || {
            runtime.block_on(reactor.service());
            receipts.try_recv().ok()
        });
        let reject_unowned_prepare = |reactor: &mut Reactor| {
            let (reply, result) = std::sync::mpsc::sync_channel(1);
            runtime.block_on(reactor.call_command(Command::Prepare(
                receipt.key.clone(),
                Arc::clone(&jitter),
                "unmatched-receipt".into(),
                reply,
            )));
            assert!(matches!(result.try_recv().unwrap(), Err(Error::Call)));
            assert!(owner.borrow().calls[&receipt.key.call].shared.is_none());
        };
        let other_registrar = socket();
        let prior = std::mem::replace(
            &mut owner.borrow_mut().settings,
            route(&other_registrar, 3, 7),
        );
        reject_unowned_prepare(&mut reactor);
        owner.borrow_mut().settings = prior;
        let token = receipt.key.call;
        owner
            .borrow_mut()
            .calls
            .get_mut(&token)
            .unwrap()
            .observation
            .direction = 1;
        reject_unowned_prepare(&mut reactor);
        owner
            .borrow_mut()
            .calls
            .get_mut(&token)
            .unwrap()
            .observation
            .direction = 0;

        let first_jitter = Arc::clone(&jitter);
        let foreground = std::thread::spawn(move || receipt.prepare(first_jitter));
        let OwnerCommand::Call(command) = wait_for("the incoming prepare was not queued", || {
            pending_commands.try_recv().ok()
        }) else {
            panic!("expected foreground call preparation");
        };
        runtime.block_on(reactor.call_command(command));
        let handle = foreground.join().unwrap().unwrap();
        let key = handle.shared.key.clone();

        // An already claimed, unanswered offer cannot replace its foreground owner.
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        runtime.block_on(reactor.call_command(Command::Prepare(
            key.clone(),
            Arc::clone(&jitter),
            handle.shared.remote.clone(),
            reply,
        )));
        assert!(matches!(result.try_recv().unwrap(), Err(Error::Call)));
        {
            let entry = owner.borrow();
            let slot = &entry.calls[&key.call];
            assert_eq!(
                (
                    entry.last.state,
                    slot.observation.direction,
                    slot.observation.state
                ),
                (2, 0, 1)
            );
            assert_eq!(slot.observation.source().unwrap(), row.remote());
            assert!(!entry.retiring && handle.shared.live());
            assert!(Arc::ptr_eq(slot.shared.as_ref().unwrap(), &handle.shared));
        }

        unsafe extern "C" fn close_step(_: *mut c_void) -> i32 {
            1
        }
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        runtime.block_on(reactor.call_command(Command::Attach(
            key.clone(),
            Step {
                callback: close_step,
                context: 0,
            },
            reply,
        )));
        assert_eq!(result.try_recv().unwrap(), Ok(()));
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _deadline = handle.shared.deadline.lock().unwrap();
            let _media = handle.shared.media.lock().unwrap();
            panic!("simulate deadline and media ownership unwinding before cleanup");
        }));
        assert!(poisoned.is_err());
        drop(handle);
        let held_release = std::cell::Cell::new(false);
        let service_with_pending_release = |reactor: &mut Reactor| {
            {
                let mut entry = owner.borrow_mut();
                entry.service(std::time::Instant::now());
                entry.next_call_batch(true);
            }
            runtime.block_on(reactor.service_outgoing());
            reactor.service_calls_with_release(|native, token| {
                if token == key.call {
                    held_release.set(true);
                    Err(crate::sip_provider::Error::Status(1))
                } else {
                    native.release_call(token)
                }
            });
        };
        let rejected = wait_for(
            "dropping the prepared handle did not retire its offer",
            || {
                service_with_pending_release(&mut reactor);
                let (packet, source) = receive()?;
                assert_eq!(source, contact);
                (!packet.starts_with("SIP/2.0 1")).then_some(packet)
            },
        );
        assert!(rejected.starts_with("SIP/2.0 480 "));
        assert_eq!(
            registrar::header(&rejected, "Call-ID"),
            "phone-single-prepared-owner@fixture.invalid"
        );
        ack_invite(&rejected, prepared_id);
        wait_for("the native token was not ready to release", || {
            service_with_pending_release(&mut reactor);
            held_release.get().then_some(())
        });
        assert!(owner.borrow().calls.contains_key(&key.call));
        wait_for("the prepared native token was not reclaimed", || {
            runtime.block_on(reactor.service());
            (!owner.borrow().calls.contains_key(&key.call)).then_some(())
        });

        // Keep the first receipt queued as a second caller cancels its deferred offer.
        let terminal_id = "adoption-after-terminal";
        invite(&registrar, contact, terminal_id);
        let queued = wait_for("the first SIP receipt did not fill the queue", || {
            runtime.block_on(reactor.service());
            let owner = owner.borrow();
            let (&token, slot) = owner.calls.first_key_value()?;
            slot.dispatched.then_some(token)
        });
        let cancelled_id = "caller-cancelled-before-handoff";
        invite(&registrar, contact, cancelled_id);
        let deferred = wait_for("the second SIP offer was not deferred", || {
            runtime.block_on(reactor.service());
            let owner = owner.borrow();
            let (&token, slot) = owner.calls.last_key_value()?;
            if token == queued {
                return None;
            }
            // This turn admitted both offers, but the first still owns the queue slot.
            assert_eq!(owner.last.state, 2);
            assert!(owner.calls[&queued].dispatched);
            assert!(!owner.calls[&queued].close.load(Ordering::Acquire));
            assert_eq!(slot.observation.state, 1);
            assert!(!slot.dispatched);
            assert!(!slot.close.load(Ordering::Acquire));
            Some(token)
        });
        {
            let mut entry = owner.borrow_mut();
            let slot = entry.calls.get_mut(&deferred).unwrap();
            assert!(slot.awaiting_handoff(false));
            assert!(!slot.awaiting_handoff(true));
            slot.close.store(true, Ordering::Release);
            assert!(!slot.awaiting_handoff(false));
            slot.close.store(false, Ordering::Release);
            slot.observation.direction = 1;
            assert!(!slot.awaiting_handoff(false));
            slot.observation.direction = 0;
            slot.observation.state = 5;
            assert!(!slot.awaiting_handoff(false));
            slot.observation.state = 1;
        }

        let deferred_call_id = format!("phone-{cancelled_id}@fixture.invalid");
        let mut deferred_reply = || {
            let (packet, source) = receive()?;
            assert_eq!(source, contact);
            (packet.starts_with("SIP/2.0 ")
                && registrar::header(&packet, "Call-ID") == deferred_call_id)
                .then_some(packet)
        };
        wait_for(
            "the deferred INVITE did not receive a provisional reply",
            || {
                runtime.block_on(reactor.service());
                deferred_reply()?.starts_with("SIP/2.0 1").then_some(())
            },
        );
        send_invite_transaction("CANCEL", &format!("<sip:desk@{contact}>"), cancelled_id);
        let mut cancel_ok = false;
        let mut invite_terminated = false;
        wait_for("the deferred SIP transaction did not cancel", || {
            runtime.block_on(reactor.service());
            let packet = deferred_reply()?;
            match registrar::header(&packet, "CSeq") {
                "1 CANCEL" => {
                    assert!(packet.starts_with("SIP/2.0 200 "));
                    cancel_ok = true;
                }
                "1 INVITE" if packet.starts_with("SIP/2.0 1") => {}
                "1 INVITE" => {
                    assert!(packet.starts_with("SIP/2.0 487 "));
                    ack_invite(&packet, cancelled_id);
                    invite_terminated = true;
                }
                other => panic!("unexpected deferred SIP transaction: {other}"),
            }
            (cancel_ok && invite_terminated).then_some(())
        });
        wait_for("the cancelled SIP token was not reclaimed", || {
            runtime.block_on(reactor.service());
            (!owner.borrow().calls.contains_key(&deferred)).then_some(())
        });
        assert!(matches!(
            owner.borrow().account.first_provisional(deferred),
            Err(ProviderError::Status(-2))
        ));
        let terminal_receipt = receipts.try_recv().unwrap();
        assert_eq!(terminal_receipt.key.call, queued);
        {
            let entry = owner.borrow();
            let offer = &entry.calls[&queued].observation;
            assert_eq!(require_route_source(offer, row.remote()), Ok(row.remote()));
            assert_eq!(require_route_source(offer, contact), Err(Error::Call));
        }
        assert!(matches!(
            receipts.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));

        let retiring_id = "adoption-during-retirement";
        let mut hold_offer = |identity| {
            invite(&registrar, contact, identity);
            wait_for("the live inbound SIP receipt did not arrive", || {
                runtime.block_on(reactor.service());
                receipts.try_recv().ok()
            })
        };
        let retiring_receipt = hold_offer(retiring_id);
        let expiring_id = "adoption-after-binding-expiry";
        let expiring_receipt = hold_offer(expiring_id);
        let expiring_token = expiring_receipt.key.call;
        let held_tokens = [
            terminal_receipt.key.call,
            retiring_receipt.key.call,
            expiring_token,
        ];

        // The product can disappear after this exact offer reaches the native owner.
        // Keep the real receipt unissued until the subsequent handoff turn.
        invite(&registrar, contact, "consumer-retired");
        let token = wait_for("incoming SIP offer never reached the account", || {
            owner.borrow_mut().service(Instant::now());
            owner
                .borrow()
                .calls
                .keys()
                .copied()
                .find(|token| !held_tokens.contains(token))
        });
        drop(receipts);
        let rejected = wait_for("unclaimed SIP offer was not refused", || {
            runtime.block_on(reactor.service());
            let (packet, source) = receive()?;
            assert_eq!(source, contact);
            if packet.starts_with("SIP/2.0 1") {
                return None;
            }
            assert_eq!(
                registrar::header(&packet, "Call-ID"),
                "phone-consumer-retired@fixture.invalid"
            );
            Some(packet)
        });
        assert!(rejected.starts_with("SIP/2.0 480 "));
        let key = Key {
            account,
            generation: 7,
            call: token,
        };
        ack_invite(&rejected, "consumer-retired");
        wait_for("the terminal native call was not reclaimed", || {
            runtime.block_on(reactor.service());
            (!owner.borrow().calls.contains_key(&token)).then_some(())
        });
        {
            let owner = owner.borrow();
            assert_eq!(owner.last.state, 2);
            assert!(matches!(
                owner.account.first_provisional(token),
                Err(ProviderError::Status(-2))
            ));
            assert_eq!(
                owner.account.respond_call(token, 480, &[]),
                Err(ProviderError::Status(-2))
            );
            assert_eq!(
                owner.account.release_call(token),
                Err(ProviderError::Status(-2))
            );
        }

        // Drive only the native context until it has coalesced the live offer into
        // a terminal observation. The host has never assigned a receipt to this call.
        let identity = "terminal-before-handoff";
        invite(&registrar, contact, identity);
        // The released adapter assigns its next token consecutively on this owner.
        let terminal = token.checked_add(1).unwrap();
        wait_for(
            "the native SIP context did not retain the new offer",
            || {
                let owner = owner.borrow();
                owner.account.service().unwrap();
                match owner.account.first_provisional(terminal) {
                    Ok(None) => Some(()),
                    Err(ProviderError::Status(-2)) => None,
                    _ => panic!("expected a pending incoming offer on the next native token"),
                }
            },
        );
        assert_eq!(owner.borrow().calls.len(), held_tokens.len());

        let mut refuse = |reactor: &mut Reactor, receipt: Receipt| {
            let jitter = Arc::clone(&jitter);
            let foreground = std::thread::spawn(move || receipt.prepare(jitter));
            let command =
                wait_for(
                    "foreground SIP preparation was not queued",
                    || match pending_commands.try_recv() {
                        Ok(OwnerCommand::Call(command)) => Some(command),
                        Err(mpsc::error::TryRecvError::Empty) => None,
                        _ => panic!("expected one SIP call preparation"),
                    },
                );
            runtime.block_on(reactor.call_command(command));
            assert!(matches!(foreground.join().unwrap(), Err(Error::Call)));
        };

        // Expiry closes the live receipts before native service publishes their terminal state.
        {
            let mut owner = owner.borrow_mut();
            let deadline = owner.binding.unwrap();
            owner.service(deadline);
            owner.next_call_batch(true);
        }
        runtime.block_on(reactor.service_outgoing());
        reactor.service_calls();
        {
            let owner = owner.borrow();
            let slot = &owner.calls[&expiring_token];
            assert!(!owner.retiring);
            assert_eq!(owner.last.state, 2);
            assert!(owner.shutdown.is_some());
            assert!(slot.dispatched);
            assert_eq!(slot.observation.state, 1);
            assert_eq!(slot.observation.direction, 0);
            assert_eq!(slot.observation.source().unwrap(), row.remote());
            assert!(slot.shared.is_none());
            assert!(slot.close.load(Ordering::Acquire));
        }
        refuse(&mut reactor, expiring_receipt);
        assert!(owner.borrow().calls[&expiring_token].shared.is_none());

        let pending_ids = [terminal_id, retiring_id, expiring_id, identity];
        wait_for(
            "native shutdown did not retire the uncollected offer",
            || {
                let owner = owner.borrow();
                owner.account.service().unwrap();
                if let Some((packet, source)) = receive() {
                    assert_eq!(source, contact);
                    if packet.starts_with("REGISTER ") {
                        assert_eq!(registrar::header(&packet, "Expires"), "0");
                        registrar
                            .send_to(registrar::response(&packet, 200, false).as_bytes(), source)
                            .unwrap();
                    } else if packet.starts_with("SIP/2.0 ")
                        && !packet.starts_with("SIP/2.0 1")
                        && let Some(id) = registrar::header(&packet, "Call-ID")
                            .strip_prefix("phone-")
                            .and_then(|id| id.strip_suffix("@fixture.invalid"))
                            .filter(|id| pending_ids.contains(id))
                    {
                        assert!(!packet.starts_with("SIP/2.0 2"));
                        ack_invite(&packet, id);
                    }
                }
                (owner.account.status().unwrap().state == 7).then_some(())
            },
        );
        {
            let mut owner = owner.borrow_mut();
            owner.collect_calls().unwrap();
            assert_eq!(owner.last.state, 2);
            assert_eq!(owner.calls.len(), held_tokens.len());
            for token in held_tokens {
                assert_eq!(owner.calls[&token].observation.state, 5);
            }
            assert!(matches!(
                owner.account.first_provisional(terminal),
                Err(ProviderError::Status(-2))
            ));
        }

        // The foreground still holds both receipts. Drive their actual prepare
        // requests at different points in the serial owner's retirement.
        refuse(&mut reactor, terminal_receipt);
        reactor.apply(Vec::new()).unwrap();
        assert!(owner.borrow().retiring);
        refuse(&mut reactor, retiring_receipt);
        wait_for("the native registration did not withdraw", || {
            runtime.block_on(reactor.service());
            if let Some((packet, source)) = receive()
                && packet.starts_with("REGISTER ")
            {
                assert_eq!(source, contact);
                assert_eq!(registrar::header(&packet, "Expires"), "0");
                registrar
                    .send_to(registrar::response(&packet, 200, false).as_bytes(), source)
                    .unwrap();
            }
            reactor.retiring.is_empty().then_some(())
        });
        assert!(reactor.active.is_empty());
        {
            let mut owner = owner.borrow_mut();
            assert!(owner.done);
            assert!(!owner.next_call_batch(false));
            assert_eq!(owner.batch_through, 0);
            assert_eq!(owner.call_batch, [0; SERVICE_BATCH]);
            assert_eq!(owner.account.status(), Err(ProviderError::Contract));
            assert!(
                owner.calls.is_empty(),
                "tracked terminal calls survived destruction"
            );
        }
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        runtime.block_on(reactor.call_command(Command::Detach(key, reply)));
        assert_eq!(result.try_recv().unwrap(), Ok(()));
    }
}

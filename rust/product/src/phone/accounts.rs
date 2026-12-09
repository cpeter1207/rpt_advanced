//! Private call admission uses only a provider-confirmed account selection.
use crate::{Error, abi, services::HostServices};
#[cfg(target_os = "linux")]
use rpt_advanced_core::config::resources::candidate::ResourceScope;
use rpt_advanced_core::{
    config::resources::{
        candidate::ResourceId,
        profiles::{PhoneProtocol, PhoneProviderSettings, ResolvedProtocolProfiles},
    },
    link::PhoneAccountId,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    mem::size_of,
    num::NonZeroU64,
    ptr::{self, NonNull},
    sync::atomic::{AtomicU64, Ordering},
};

/// A private-record, declaring-owner or mailbox-access revocation is fenced
/// from the first apply turn until publication. This contains no PIN data.
#[derive(Default)]
pub(crate) struct MailboxChanges(BTreeSet<(ResourceId, ResourceId)>);

impl MailboxChanges {
    #[cfg(target_os = "linux")]
    pub(crate) fn between(
        old: &rpt_advanced_core::config::resources::generation::RuntimeConfiguration,
        new: &rpt_advanced_core::config::resources::generation::RuntimeConfiguration,
        mut unchanged: impl FnMut(ResourceId) -> bool,
    ) -> Self {
        let mut changed = BTreeSet::new();
        for (scope, selection) in &old.scopes {
            let ResourceScope::Port(port) = *scope else {
                continue;
            };
            let next = new.scopes.get(scope);
            let phone = new
                .protocols
                .port(port)
                .and_then(|port| port.phone_patch.as_ref());
            for (number, mailbox) in &selection.mailboxes.effective {
                let same = next
                    .and_then(|next| next.mailboxes.effective.get(number))
                    .is_some_and(|next| {
                        next.binding == mailbox.binding && next.number == mailbox.number
                    });
                let permitted =
                    phone.is_none_or(|phone| phone.settings.allows_mailbox(&mailbox.number));
                if !same || !unchanged(mailbox.binding.id) || !permitted {
                    changed.insert((port, mailbox.binding.id));
                }
            }
        }
        Self(changed)
    }
}

/// Last fully confirmed native selection, retained by the serialized Host.
#[derive(Default)]
pub(crate) struct Accounts(BTreeMap<PhoneAccountId, Account>);
struct Account {
    port: ResourceId,
    binding: ResourceId,
    local: String,
    provider: PhoneProviderSettings,
    generation: NonZeroU64,
}

/// Copy of the exact live SIP selection used by one bounded outgoing job.
#[derive(Clone)]
pub(crate) struct DialAccount {
    pub(crate) port: ResourceId,
    pub(crate) binding: ResourceId,
    pub(crate) identity: PhoneAccountId,
    pub(crate) generation: u64,
}

impl Account {
    fn registered(&self, services: HostServices) -> bool {
        services
            .phone_account_status(self.port, self.binding, self.generation.get())
            .is_some_and(|status| status.state == 2)
    }
}

impl Accounts {
    fn admitted_port(
        &self,
        local: &str,
        identity: &PhoneAccountId,
        generation: u64,
    ) -> Option<ResourceId> {
        self.0
            .get(identity)
            .filter(|owner| owner.local == local && owner.generation.get() == generation)
            .map(|owner| owner.port)
    }

    pub(crate) fn admits(&self, local: &str, identity: &PhoneAccountId, generation: u64) -> bool {
        self.admitted_port(local, identity, generation).is_some()
    }

    /// Private records are lent from the final authenticated store graph. The
    /// C boundary copies their bytes during prepare; this plan owns none.
    pub(crate) fn prepare<'a>(
        &self,
        services: HostServices,
        profiles: &ResolvedProtocolProfiles,
        mut credential: impl FnMut(ResourceId) -> Option<&'a [u8]>,
        mut unchanged: impl FnMut(ResourceId) -> bool,
    ) -> Result<Prepared, Error> {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let mut next = Accounts::default();
        let mut rows = Vec::new();
        for (port, public) in profiles.ports().filter(|(_, port)| port.metadata.enabled) {
            let Some(phone) = &public.phone_patch else {
                continue;
            };
            // Resolved profiles have an explicit local PhonePatch binding with a unique ID.
            let binding = phone.binding;
            let Some(endpoint) = phone.settings.provider.account_identity() else {
                continue;
            };
            let Some(secret) = credential(binding.id) else {
                continue;
            };
            let label =
                PhoneAccountId::new(&binding.id.to_string()).map_err(|_| Error::Admission)?;
            let generation = match self.0.get(&label) {
                Some(old)
                    if old.port == port
                        && old.provider == phone.settings.provider
                        && unchanged(binding.id) =>
                {
                    old.generation
                }
                _ => {
                    let prior = LAST
                        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                        .map_err(|_| Error::Reservation)?;
                    NonZeroU64::new(prior + 1).ok_or(Error::Reservation)?
                }
            };
            let timing = phone.jitter.timing();
            let span = |bytes: &[u8]| abi::rptadv_peer_bytes_v1 {
                data: bytes.as_ptr(),
                length: bytes.len(),
            };
            rows.push(abi::rptadv_phone_account_v1 {
                struct_size: size_of::<abi::rptadv_phone_account_v1>() as u32,
                abi_version: 1,
                port_uuid: *port.uuid().as_bytes(),
                account_uuid: *binding.id.uuid().as_bytes(),
                generation: generation.get(),
                protocol: match endpoint.protocol {
                    PhoneProtocol::Sip => 1,
                    PhoneProtocol::Iax2 => 2,
                },
                port: u32::from(endpoint.port),
                server: span(endpoint.server.as_bytes()),
                username: span(endpoint.username.as_bytes()),
                credential: span(secret),
                jitter_minimum_ms: timing.minimum_ms,
                jitter_initial_ms: timing.initial_ms,
                jitter_maximum_ms: timing.maximum_ms,
                reserved: 0,
            });
            next.0.insert(
                label,
                Account {
                    port,
                    binding: binding.id,
                    local: port.to_string(),
                    provider: phone.settings.provider.clone(),
                    generation,
                },
            );
        }
        let token = if rows.is_empty() && self.0.is_empty() {
            None
        } else {
            let group = services.phone_provider()?;
            if !next.0.is_empty() {
                crate::services::phone_media::PhoneClock::prepare(services)?;
            }
            let mut token = ptr::null_mut();
            // The registry and credential owner outlive all borrowed spans in rows.
            let code = unsafe {
                group.prepare.unwrap()(services.context(), rows.as_ptr(), rows.len(), &mut token)
            };
            if code != 0 {
                return Err(Error::Admission);
            }
            Some(NonNull::new(token).ok_or(Error::Admission)?)
        };
        Ok(Prepared {
            services,
            token,
            next,
            phase: Phase::Prepared,
            mailboxes: MailboxChanges::default(),
        })
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Phase {
    Prepared,
    Applying,
    Failed,
    Applied,
    Restoring,
    Restored,
}

pub(crate) struct Prepared {
    services: HostServices,
    token: Option<NonNull<c_void>>,
    next: Accounts,
    phase: Phase,
    mailboxes: MailboxChanges,
}

// The frontend contract allows logical serialized ownership on a migrating
// control executor. Native reactor-affine objects stay on their original owner.
unsafe impl Send for Prepared {}

impl Prepared {
    /// Publish no account to ingress until the actual frontend and all account
    /// observations agree on the exact expected native generations.
    pub(crate) fn apply(&mut self) -> Result<bool, Error> {
        match self.phase {
            Phase::Applied => return Ok(true),
            Phase::Prepared | Phase::Applying => self.phase = Phase::Applying,
            Phase::Failed | Phase::Restoring | Phase::Restored => return Err(Error::Admission),
        }
        if let Some(token) = self.token {
            let group = self.services.phone_provider()?;
            match unsafe { group.apply.unwrap()(self.services.context(), token.as_ptr()) } {
                0 => {}
                1 => return Ok(false),
                _ => {
                    self.phase = Phase::Failed;
                    return Err(Error::Operation);
                }
            }
            if self
                .next
                .0
                .values()
                .any(|account| !account.registered(self.services))
            {
                self.phase = Phase::Failed;
                return Err(Error::Operation);
            }
        }
        self.phase = Phase::Applied;
        Ok(true)
    }

    /// Keep the token for every pending/indeterminate reverse.
    pub(crate) fn restore(&mut self) -> Result<bool, Error> {
        if self.phase == Phase::Restored {
            return Ok(true);
        }
        self.phase = Phase::Restoring;
        if let Some(token) = self.token {
            let group = self.services.phone_provider()?;
            match unsafe { group.restore.unwrap()(self.services.context(), token.as_ptr()) } {
                0 => {}
                1 => return Ok(false),
                _ => return Err(Error::Operation),
            }
        }
        self.phase = Phase::Restored;
        Ok(true)
    }

    /// The aggregate calls this only after native apply/restore and its own
    /// terminal selection. Any refused release keeps both the ticket and map.
    pub(crate) fn finish(&mut self, active: &mut Accounts) -> Result<(), Error> {
        self.ready_to_finish(active)?;
        if let Some(token) = self.token {
            let group = self.services.phone_provider()?;
            if unsafe { group.release.unwrap()(self.services.context(), token.as_ptr()) } != 0 {
                return Err(Error::Operation);
            }
            self.token = None;
        }
        if self.phase == Phase::Applied {
            *active = std::mem::take(&mut self.next);
            self.phase = Phase::Restored;
        }
        Ok(())
    }

    fn ready_to_finish(&self, active: &Accounts) -> Result<(), Error> {
        if matches!(
            self.phase,
            Phase::Applying | Phase::Failed | Phase::Restoring
        ) {
            return Err(Error::Reservation);
        }
        let selected = match self.phase {
            Phase::Applied => Some(&self.next),
            Phase::Restored => Some(active),
            _ => None,
        };
        if selected.is_some_and(|rows| {
            rows.0
                .values()
                .any(|owner| !owner.registered(self.services))
        }) {
            return Err(Error::Operation);
        }
        Ok(())
    }
}

/// Serialized authority and its single retained transition. The product never
/// lends an opaque transaction to a future or drops it on a failed callback.
#[derive(Default)]
pub(crate) struct Participant {
    active: Accounts,
    pending: Option<(NonZeroU64, Prepared)>,
    transitioning: bool,
    held_accounts: BTreeSet<PhoneAccountId>,
    held_mailboxes: MailboxChanges,
    stopping: bool,
    stop_withdrawal: bool,
}
impl Participant {
    pub(crate) fn observations(&self) -> impl Iterator<Item = (ResourceId, ResourceId, u64)> + '_ {
        self.active
            .0
            .iter()
            .filter(|(id, _)| {
                !self.stopping && !self.transitioning && !self.held_accounts.contains(*id)
            })
            .map(|(_, a)| (a.port, a.binding, a.generation.get()))
    }
    pub(crate) fn dial_selection(
        &self,
        services: HostServices,
        local: &str,
    ) -> Option<DialAccount> {
        let (identity, owner) = self.active.0.iter().find(|(identity, owner)| {
            owner.local == local
                && owner
                    .provider
                    .account_identity()
                    .is_some_and(|endpoint| endpoint.protocol == PhoneProtocol::Sip)
                && self.registered(services, local, identity, owner.generation.get())
        })?;
        Some(DialAccount {
            port: owner.port,
            binding: owner.binding,
            identity: identity.clone(),
            generation: owner.generation.get(),
        })
    }

    pub(crate) fn ready_to_finish(&self, attempt: NonZeroU64) -> Result<(), Error> {
        let (_, staged) = self
            .pending
            .as_ref()
            .filter(|(serial, _)| *serial == attempt)
            .ok_or(Error::Admission)?;
        staged.ready_to_finish(&self.active)
    }

    /// Whether this exact aggregate attempt retains a native phone reservation.
    pub(crate) fn has_pending(&self, attempt: NonZeroU64) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|(pending, _)| *pending == attempt)
    }

    pub(crate) fn stage<'s>(
        &mut self,
        attempt: NonZeroU64,
        services: HostServices,
        profiles: &ResolvedProtocolProfiles,
        credential: impl FnMut(ResourceId) -> Option<&'s [u8]>,
        unchanged: impl FnMut(ResourceId) -> bool,
        mailboxes: MailboxChanges,
    ) -> Result<(), Error> {
        if self.stopping {
            return Err(Error::Reservation);
        }
        if let Some((old, prior)) = self.pending.as_ref() {
            if *old == attempt {
                return if prior.phase == Phase::Prepared {
                    Ok(())
                } else {
                    Err(Error::Reservation)
                };
            }
            // A new prepare may replace an unused reservation, never one that
            // is applying, restoring or retained after an uncertain outcome.
            self.discard(*old)?;
        }
        let mut staged = self
            .active
            .prepare(services, profiles, credential, unchanged)?;
        staged.mailboxes = mailboxes;
        self.pending = Some((attempt, staged));
        Ok(())
    }
    fn pending(&mut self, attempt: NonZeroU64) -> Result<&mut Prepared, Error> {
        self.pending
            .as_mut()
            .filter(|(id, _)| *id == attempt)
            .map(|(_, value)| value)
            .ok_or(Error::Admission)
    }
    pub(crate) fn apply(&mut self, attempt: NonZeroU64) -> Result<bool, Error> {
        self.pending(attempt)?;
        self.transitioning = true;
        self.pending(attempt)?.apply()
    }
    pub(crate) fn restore(&mut self, attempt: NonZeroU64) -> Result<bool, Error> {
        self.pending(attempt)?.restore()
    }
    pub(crate) fn finish(&mut self, attempt: NonZeroU64) -> Result<(), Error> {
        let (id, prepared) = self.pending.as_mut().ok_or(Error::Admission)?;
        if *id != attempt {
            return Err(Error::Admission);
        }
        let publishing = prepared.phase == Phase::Applied;
        prepared.finish(&mut self.active)?;
        if publishing {
            self.held_accounts.clear();
            self.held_mailboxes.0.clear();
        }
        self.pending.take();
        self.transitioning = false;
        Ok(())
    }
    pub(crate) fn registered(
        &self,
        services: HostServices,
        local: &str,
        identity: &PhoneAccountId,
        generation: u64,
    ) -> bool {
        self.admits(local, identity, generation)
            && self
                .active
                .0
                .get(identity)
                .is_some_and(|account| account.registered(services))
    }
    pub(crate) fn admits_mailbox(&self, port: ResourceId, binding: ResourceId) -> bool {
        !self.stopping
            && !self.held_mailboxes.0.contains(&(port, binding))
            && (!self.transitioning
                || self
                    .pending
                    .as_ref()
                    .is_some_and(|(_, pending)| !pending.mailboxes.0.contains(&(port, binding))))
    }

    /// Return the typed port of the currently admitted native phone source.
    pub(crate) fn admitted_port(
        &self,
        local: &str,
        account: &PhoneAccountId,
        generation: u64,
    ) -> Option<ResourceId> {
        if self.stopping || self.held_accounts.contains(account) {
            return None;
        }
        let port = self.active.admitted_port(local, account, generation)?;
        (!self.transitioning
            || self
                .pending
                .as_ref()
                .is_some_and(|(_, staged)| staged.next.admits(local, account, generation)))
        .then_some(port)
    }

    pub(crate) fn admits(&self, local: &str, account: &PhoneAccountId, generation: u64) -> bool {
        self.admitted_port(local, account, generation).is_some()
    }
}

impl Participant {
    /// A deallocated aggregate ticket can no longer be published. Confirm any
    /// necessary reversal before returning its exact native reservation.
    pub(crate) fn abandon(&mut self, attempt: NonZeroU64) -> Result<bool, Error> {
        if self.pending(attempt)?.phase == Phase::Prepared {
            self.discard(attempt)?;
        } else {
            // The aggregate never confirmed this attempt. Restore the actual native
            // accounts for reuse, retaining affected admission fences until a
            // subsequent exact aggregate confirmation.
            let (_, prepared) = self.pending.as_ref().ok_or(Error::Reservation)?;
            self.held_accounts.extend(
                self.active
                    .0
                    .iter()
                    .filter(|(id, owner)| {
                        !prepared
                            .next
                            .admits(&owner.local, id, owner.generation.get())
                    })
                    .map(|(id, _)| id.clone()),
            );
            self.held_mailboxes
                .0
                .extend(prepared.mailboxes.0.iter().copied());
            if !self.restore(attempt)? {
                return Ok(false);
            }
            self.finish(attempt)?;
        }
        Ok(true)
    }

    /// Discard only an unactivated reservation for its real staging attempt.
    /// Preserve a busy or failed native ticket until explicit restore/finish.
    pub(crate) fn discard(&mut self, attempt: NonZeroU64) -> Result<(), Error> {
        let value = self.pending(attempt)?;
        if value.phase != Phase::Prepared {
            return Err(Error::Reservation);
        }
        self.finish(attempt)
    }
}

impl Participant {
    /// First reverse any in-flight aggregate choice, then use the same genuine
    /// native participant to withdraw all selected accounts. False retains all
    /// tokens/DSOs for the next Engine::stop poll.
    pub(crate) fn stop(&mut self, services: HostServices) -> Result<bool, Error> {
        self.stopping = true;
        if let Some((serial, staged)) = self.pending.as_ref() {
            let serial = *serial;
            let phase = staged.phase;
            if self.stop_withdrawal
                && !matches!(phase, Phase::Failed | Phase::Restoring | Phase::Restored)
            {
                if !self.apply(serial)? {
                    return Ok(false);
                }
                self.finish(serial)?;
                return Ok(true);
            }
            self.stop_withdrawal = false;
            if phase == Phase::Prepared {
                self.discard(serial)?;
            } else {
                if !self.restore(serial)? {
                    return Ok(false);
                }
                self.finish(serial)?;
            }
        }
        if self.active.0.is_empty() {
            return Ok(true);
        }
        // No adoption can run after stopping is latched, and the old ticket
        // above has been consumed. The stop marker never escapes to providers.
        let serial = NonZeroU64::MIN;
        self.pending = Some((
            serial,
            self.active.prepare(
                services,
                &ResolvedProtocolProfiles::default(),
                |_| None,
                |_| false,
            )?,
        ));
        self.stop_withdrawal = true;
        if !self.apply(serial)? {
            return Ok(false);
        }
        self.finish(serial)?;
        Ok(true)
    }
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use super::*;
    use crate::{
        fixture::station::{self, LOCAL},
        link::session::tests::{fixture_phone_provider, peer_table},
        management::PreparedConfiguration,
    };
    use rpt_advanced_core::config::resources::candidate::ResourceKind;
    use rptadv_private_phone_host::abi as phone_abi;
    use serde_json::json;
    use std::sync::{Mutex, MutexGuard};

    #[derive(Default)]
    struct Provider {
        selected: Option<u64>,
        registered: bool,
        refuse_prepare: bool,
        refuse_apply: bool,
        refuse_restore: bool,
        pending_restore: bool,
        refuse_release: bool,
        prepared: usize,
        released: usize,
    }

    struct Selection {
        prior: Option<u64>,
        next: Option<u64>,
    }

    unsafe fn state<'a>(context: *mut c_void) -> MutexGuard<'a, Provider> {
        // SAFETY: all table calls borrow the same live test-owned context.
        unsafe { &*context.cast::<Mutex<Provider>>() }
            .lock()
            .unwrap()
    }

    unsafe extern "C" fn prepare(
        context: *mut c_void,
        rows: *const phone_abi::rptadv_phone_account_v1,
        count: usize,
        output: *mut *mut c_void,
    ) -> i32 {
        let mut provider = unsafe { state(context) };
        // SAFETY: Product lends this unique output and the complete advertised span.
        unsafe { output.write(ptr::null_mut()) };
        if std::mem::take(&mut provider.refuse_prepare) || count > 1 {
            return -1;
        }
        let next = (count == 1).then(|| unsafe { (*rows).generation });
        let selection = Selection {
            prior: provider.selected,
            next,
        };
        provider.prepared += 1;
        unsafe { output.write(Box::into_raw(Box::new(selection)).cast()) };
        0
    }

    unsafe extern "C" fn apply(context: *mut c_void, token: *mut c_void) -> i32 {
        // SAFETY: this provider retains the allocated selection through release.
        let selection = unsafe { &*token.cast::<Selection>() };
        let mut provider = unsafe { state(context) };
        if std::mem::take(&mut provider.refuse_apply) {
            return -1;
        }
        provider.selected = selection.next;
        0
    }

    unsafe extern "C" fn restore(context: *mut c_void, token: *mut c_void) -> i32 {
        let mut provider = unsafe { state(context) };
        if std::mem::take(&mut provider.refuse_restore) {
            return -1;
        }
        if std::mem::take(&mut provider.pending_restore) {
            return 1;
        }
        // SAFETY: an incomplete reverse leaves both generations in the same live token.
        provider.selected = unsafe { &*token.cast::<Selection>() }.prior;
        0
    }

    unsafe extern "C" fn release(context: *mut c_void, token: *mut c_void) -> i32 {
        let mut provider = unsafe { state(context) };
        if std::mem::take(&mut provider.refuse_release) {
            return -1;
        }
        // SAFETY: this successful release consumes the unique fixture token.
        drop(unsafe { Box::from_raw(token.cast::<Selection>()) });
        provider.released += 1;
        0
    }

    unsafe extern "C" fn observe(
        context: *mut c_void,
        _: *const u8,
        _: *const u8,
        generation: u64,
        output: *mut phone_abi::rptadv_phone_account_status_v1,
    ) -> i32 {
        let provider = unsafe { state(context) };
        // SAFETY: Product passes the complete initialized output record.
        let output = unsafe { &mut *output };
        if provider.selected == Some(generation) {
            output.generation = generation;
            output.state = if provider.registered { 2 } else { 1 };
        }
        0
    }

    #[test]
    fn failed_replacement_retains_the_incumbent_until_reverse_and_release_finish() {
        let provider = phone_abi::rptadv_phone_provider_v2 {
            prepare: Some(prepare),
            apply: Some(apply),
            restore: Some(restore),
            release: Some(release),
            observe: Some(observe),
            ..*fixture_phone_provider()
        };
        let state = Mutex::new(Provider {
            registered: true,
            ..Default::default()
        });
        let mut table = peer_table(true, true, true);
        table.phone_provider = ptr::from_ref(&provider).cast();
        table.context = ptr::from_ref(&state).cast_mut().cast();
        // SAFETY: both descriptor allocations and the context outlive every transaction.
        let services = unsafe { HostServices::open(&table) }.unwrap();
        let configuration_at = |local, protocol, port| {
            station::prepare(
                &[(local, "1000", json!({}))],
                &[
                    (
                        local,
                        ResourceKind::Interface,
                        "",
                        json!({"audio":{"device_identifier":"usb"}}),
                    ),
                    (
                        local,
                        ResourceKind::PhonePatch,
                        "",
                        json!({"provider":{
                            "protocol":protocol,"server":"127.0.0.1","port":port,"username":"desk"
                        }}),
                    ),
                ],
            )
        };
        let configuration = |protocol, port| configuration_at(LOCAL, protocol, port);
        let stage =
            |phone: &mut Participant, serial: u64, selected: &PreparedConfiguration, unchanged| {
                let credential = if unchanged {
                    b"fixture".as_slice()
                } else {
                    b"rotated fixture".as_slice()
                };
                phone.stage(
                    NonZeroU64::new(serial).unwrap(),
                    services,
                    &selected.runtime().protocols,
                    |_| Some(credential),
                    |_| unchanged,
                    MailboxChanges::default(),
                )
            };
        let initial = configuration("sip", 5060);
        let replacement = configuration("sip", 5061);
        let mut phone = Participant::default();
        stage(&mut phone, 1, &initial, true).unwrap();
        assert_eq!(phone.apply(NonZeroU64::MIN), Ok(true));
        phone.finish(NonZeroU64::MIN).unwrap();
        let incumbent = phone.observations().next().unwrap();

        state.lock().unwrap().refuse_prepare = true;
        assert_eq!(
            stage(&mut phone, 2, &replacement, true),
            Err(Error::Admission)
        );
        assert_eq!(phone.observations().next(), Some(incumbent));

        let attempt = NonZeroU64::new(3).unwrap();
        stage(&mut phone, attempt.get(), &replacement, true).unwrap();
        state.lock().unwrap().registered = false;
        assert_eq!(phone.apply(attempt), Err(Error::Operation));
        assert!(phone.observations().next().is_none());

        state.lock().unwrap().refuse_restore = true;
        assert_eq!(phone.restore(attempt), Err(Error::Operation));
        assert_eq!(phone.restore(attempt), Ok(true));
        assert_eq!(phone.finish(attempt), Err(Error::Operation));
        {
            let mut provider = state.lock().unwrap();
            assert_eq!(provider.selected, Some(incumbent.2));
            assert_eq!((provider.prepared, provider.released), (2, 1));
            provider.registered = true;
            provider.refuse_release = true;
        }
        assert_eq!(phone.finish(attempt), Err(Error::Operation));
        assert!(phone.observations().next().is_none());
        phone.finish(attempt).unwrap();
        assert_eq!(phone.observations().next(), Some(incumbent));

        let call = phone.dial_selection(services, LOCAL).unwrap();
        assert!(!phone.admits(station::SECOND_LOCAL, &call.identity, call.generation));
        let rotation = NonZeroU64::new(4).unwrap();
        stage(&mut phone, rotation.get(), &initial, false).unwrap();
        assert_eq!(phone.apply(rotation), Ok(true));
        let renewed = state.lock().unwrap().selected.unwrap();
        assert_ne!(renewed, call.generation);
        assert!(phone.dial_selection(services, LOCAL).is_none());

        // Restore the native incumbent, but keep call admission fenced until
        // a subsequent configuration adoption confirms the restored account.
        assert_eq!(phone.abandon(rotation), Ok(true));
        assert_eq!(state.lock().unwrap().selected, Some(call.generation));
        assert!(!phone.admits(LOCAL, &call.identity, call.generation));
        assert!(phone.dial_selection(services, LOCAL).is_none());

        let retry = NonZeroU64::new(5).unwrap();
        stage(&mut phone, retry.get(), &initial, true).unwrap();
        assert_eq!(phone.apply(retry), Ok(true));
        phone.finish(retry).unwrap();
        assert_eq!(
            phone.dial_selection(services, LOCAL).unwrap().generation,
            call.generation
        );

        let iax = configuration("iax2", 4569);
        let switch = NonZeroU64::new(6).unwrap();
        stage(&mut phone, switch.get(), &iax, true).unwrap();
        assert_eq!(phone.apply(switch), Ok(true));
        phone.finish(switch).unwrap();
        let (port, binding, generation) = phone.observations().next().unwrap();
        assert_eq!((port, binding), (call.port, call.binding));
        assert_ne!(generation, call.generation);
        assert!(phone.registered(services, LOCAL, &call.identity, generation));
        assert!(phone.dial_selection(services, LOCAL).is_none());

        state.lock().unwrap().refuse_release = true;
        assert_eq!(phone.stop(services), Err(Error::Operation));
        assert!(phone.observations().next().is_none());
        assert!(!phone.admits(LOCAL, &call.identity, generation));
        assert_eq!(state.lock().unwrap().released, 5);
        assert_eq!(phone.stop(services), Ok(true));
        let receipt = || {
            let provider = state.lock().unwrap();
            (provider.selected, provider.prepared, provider.released)
        };
        assert_eq!(receipt(), (None, 6, 6));

        // Run a fresh selection through a refused withdrawal and an asynchronous reverse.
        let mut phone = Participant::default();
        stage(&mut phone, 1, &initial, true).unwrap();
        assert_eq!(phone.apply(NonZeroU64::MIN), Ok(true));
        phone.finish(NonZeroU64::MIN).unwrap();
        let incumbent = phone.dial_selection(services, LOCAL).unwrap();
        let selected = Some(incumbent.generation);
        assert_eq!(receipt(), (selected, 7, 7));

        state.lock().unwrap().refuse_prepare = true;
        assert_eq!(phone.stop(services), Err(Error::Admission));
        assert_eq!(receipt(), (selected, 7, 7));
        assert!(phone.dial_selection(services, LOCAL).is_none());
        assert!(phone.observations().next().is_none());

        state.lock().unwrap().refuse_apply = true;
        assert_eq!(phone.stop(services), Err(Error::Operation));
        assert_eq!(receipt(), (selected, 8, 7));
        assert!(!phone.admits(LOCAL, &incumbent.identity, incumbent.generation));

        state.lock().unwrap().pending_restore = true;
        assert_eq!(phone.stop(services), Ok(false));
        assert_eq!(receipt(), (selected, 8, 7));
        assert_eq!(
            stage(&mut phone, 2, &replacement, true),
            Err(Error::Reservation)
        );

        assert_eq!(phone.stop(services), Ok(true));
        assert_eq!(receipt(), (None, 9, 9));
        assert!(phone.dial_selection(services, LOCAL).is_none());
        assert_eq!(phone.stop(services), Ok(true));
        assert_eq!(receipt(), (None, 9, 9));

        // A replacement graph can bind the same public account to a different radio port.
        let mut phone = Participant::default();
        let moved = configuration_at(station::SECOND_LOCAL, "sip", 5060);
        let mut adopt = |serial, config| {
            let id = NonZeroU64::new(serial).unwrap();
            stage(&mut phone, serial, config, true).unwrap();
            assert_eq!(phone.apply(id), Ok(true));
            phone.finish(id).unwrap();
            phone.observations().next().unwrap()
        };
        let (old_port, old_binding, old_generation) = adopt(1, &initial);
        let (new_port, binding, generation) = adopt(2, &moved);
        assert_ne!(old_port, new_port);
        assert_eq!(old_binding, binding);
        assert_ne!(old_generation, generation);
        assert!(phone.dial_selection(services, LOCAL).is_none());
        let selected = phone
            .dial_selection(services, station::SECOND_LOCAL)
            .unwrap();
        assert_eq!((selected.port, selected.generation), (new_port, generation));
        assert_eq!(phone.stop(services), Ok(true));
    }
}

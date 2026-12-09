//! Mailbox verification and prepared prompts on the existing serialized call owner.
use super::*;
use crate::{
    link::private_phone::Digit,
    phone::{CallerMailbox, PhoneLogin},
};
use crate::{management::native::AccountCredentials, phone::accounts::MailboxChanges};
use rpt_advanced_core::config::resources::{
    candidate::{ResourceId, ResourceScope},
    generation::RuntimeConfiguration,
    profiles::{PhonePatchProfileSettings, ProtocolProfile, credentials::CredentialSlot},
};
use rpt_advanced_core::link::{MailboxId, PhoneAccountId};
use rpt_advanced_core::messages::PhoneAuthenticationPrompt;
use std::num::NonZeroU64;

/// Verify that the selected profile still permits this authenticated caller.
pub(super) fn validate_phone_grammar_profile(
    profile: &ProtocolProfile<PhonePatchProfileSettings>,
    account: &PhoneAccountId,
    mailbox: &MailboxId,
) -> Result<(), RuntimeError> {
    if profile.binding.id.to_string() != account.as_str()
        || !profile.settings.allows_mailbox(mailbox)
    {
        return Err(RuntimeError::Rejected);
    }
    Ok(())
}

fn adopted_mailbox_matches(
    configuration: &RuntimeConfiguration,
    port: ResourceId,
    record: &CallerMailbox,
) -> bool {
    configuration
        .scopes
        .get(&ResourceScope::Port(port))
        .and_then(|scope| scope.mailboxes.effective.get(record.id.as_str()))
        .is_some_and(|current| {
            Some(current.binding.id) == record.binding
                && current.first_name == record.first_name
                && current.callsign == record.callsign
        })
}

impl Host {
    /// Borrow the source of an authenticated reply that still belongs to this port.
    pub(super) fn current_phone_reply<'reply>(
        &self,
        local: &str,
        reply: &'reply PeerReply,
    ) -> Result<&'reply PhoneSource, RuntimeError> {
        let source = reply.phone_source().ok_or(RuntimeError::Rejected)?;
        (reply.phone_authenticated() && self.phone_calls.local(source, reply) == Some(local))
            .then_some(source)
            .ok_or(RuntimeError::Rejected)
    }

    pub(super) fn phone_link_event(
        &mut self,
        local: &str,
        remote: &str,
        connected: bool,
        echo_callsign: Option<&str>,
        reply: &PeerReply,
    ) -> Result<bool, RuntimeError> {
        let caller = self.current_phone_reply(local, reply)?;
        if let Some(stream) =
            self.runtime
                .prepare_phone_link_event(local, remote, connected, echo_callsign, reply)?
        {
            self.queue_phone_reply(caller, reply, stream)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(super) fn phone_operation_result(
        &mut self,
        local: &str,
        reply: &PeerReply,
        result: OperationResult,
    ) -> Result<(), RuntimeError> {
        let source = self.current_phone_reply(local, reply)?;
        let stream = self
            .runtime
            .prepare_phone_operation_result(local, result, reply)?;
        self.queue_phone_reply(source, reply, stream)
    }

    pub(crate) fn authorize_phone_owner(
        &self,
        local: &str,
        account: &rpt_advanced_core::link::PhoneAccountId,
        generation: u64,
    ) -> Result<(), RuntimeError> {
        self.runtime
            .settings(local)
            .ok_or(RuntimeError::MissingNode)?;
        self.phone_accounts
            .registered(self.services, local, account, generation)
            .then_some(())
            .ok_or(RuntimeError::Rejected)
    }

    /// Phase-one input comes from the aggregate's exact final credential owner.
    /// An unused preparation can be discarded by finishing without applying it.
    pub(crate) fn prepare_private_accounts(
        &mut self,
        attempt: NonZeroU64,
        next: &RuntimeConfiguration,
        credentials: &AccountCredentials,
    ) -> Result<(), RuntimeError> {
        let old = self.radio_preparation.credentials.as_deref();
        let same = |id, slot| old.is_some_and(|old| old.unchanged(credentials, id, slot));
        let changes = self
            .runtime
            .modular_configuration()
            .map_or_else(MailboxChanges::default, |active| {
                MailboxChanges::between(active, next, |id| same(id, CredentialSlot::Pin))
            });
        self.phone_accounts
            .stage(
                attempt,
                self.services,
                &next.protocols,
                |id| {
                    credentials
                        .get(id, CredentialSlot::Phone)
                        .map(|secret| secret.expose_bytes())
                },
                |id| same(id, CredentialSlot::Phone),
                changes,
            )
            .map_err(|_| RuntimeError::Preparation)
    }
    pub(super) fn reap_abandoned_accounts(&mut self) -> Result<bool, RuntimeError> {
        let Some(owner) = &self.radio_preparation.account_owner else {
            return Ok(true);
        };
        if owner.key.upgrade().is_some() {
            return Ok(true);
        }
        if owner.started {
            return Ok(false);
        }
        if !self.echo.abandon(self.services, owner.attempt)? {
            return Ok(false);
        }
        if self.asl.has_staged(owner.attempt) {
            if !self.asl.dormant(owner.attempt)
                || !self
                    .asl
                    .step(self.services, owner.attempt, asl::Phase::Finish)?
            {
                return Ok(false);
            }
            self.asl.release(owner.attempt)?;
        }
        if self.phone_accounts.has_pending(owner.attempt)
            && !self
                .phone_accounts
                .abandon(owner.attempt)
                .map_err(|_| RuntimeError::Device)?
        {
            return Ok(false);
        }
        self.radio_preparation.account_owner = None;
        Ok(true)
    }
    pub(crate) fn apply_private_accounts(
        &mut self,
        attempt: NonZeroU64,
    ) -> Result<bool, RuntimeError> {
        self.radio_preparation
            .account_owner
            .as_mut()
            .filter(|owner| owner.attempt == attempt)
            .ok_or(RuntimeError::Rejected)?
            .started = true;
        let result = self
            .phone_accounts
            .apply(attempt)
            .map_err(|_| RuntimeError::Device);
        #[cfg(target_os = "linux")]
        self.recheck_phone_dials();
        // Once adoption starts, changed accounts lose ingress and command grants
        // even if a registrar remains pending or the overall transaction reverses.
        self.reconcile_private_calls(None);
        result
    }
    pub(crate) fn restore_private_accounts(
        &mut self,
        attempt: NonZeroU64,
    ) -> Result<bool, RuntimeError> {
        self.phone_accounts
            .restore(attempt)
            .map_err(|_| RuntimeError::Device)
    }
    /// Finish the phone owner transition, checking retained mailboxes against
    /// the adopted configuration. A rollback retains the prior mailbox policy.
    pub(crate) fn finish_private_accounts(
        &mut self,
        attempt: NonZeroU64,
        adopted: Option<&RuntimeConfiguration>,
    ) -> Result<(), RuntimeError> {
        self.phone_accounts
            .finish(attempt)
            .map_err(|_| RuntimeError::Device)?;
        self.reconcile_private_calls(adopted);
        Ok(())
    }

    fn reconcile_private_calls(&mut self, adopted: Option<&RuntimeConfiguration>) {
        let accounts = &self.phone_accounts;
        let ended = self.phone_calls.retain_current(|local, source, mailbox| {
            let Some(port) =
                accounts.admitted_port(local, source.account(), source.account_generation())
            else {
                return false;
            };
            mailbox.is_none_or(|record| {
                record
                    .binding
                    .is_none_or(|binding| accounts.admits_mailbox(port, binding))
                    && adopted.is_none_or(|configuration| {
                        adopted_mailbox_matches(configuration, port, record)
                    })
            })
        });
        for retired in ended {
            self.retire_phone_source(retired);
        }
    }

    pub(super) fn pump_private_input(&mut self, clock: RuntimeClock) {
        if self.runtime.modular_configuration().is_some() {
            let services = self.services;
            let accounts = &self.phone_accounts;
            let retired = self.phone_calls.retain_current(|local, source, _| {
                accounts.registered(
                    services,
                    local,
                    source.account(),
                    source.account_generation(),
                )
            });
            for call in retired {
                self.retire_phone_source(call);
            }
        }
        for (local, source, reply, digit) in self.phone_calls.poll_inputs() {
            let result = self.private_digit(&local, &source, &reply, digit, clock);
            if let Err(error) = result {
                let reported = reply.phone_authenticated()
                    && self
                        .authorize_phone_owner(
                            &local,
                            source.account(),
                            source.account_generation(),
                        )
                        .is_ok()
                    && self
                        .prepare_login_prompt(
                            &source,
                            &reply,
                            match error {
                                RuntimeError::Rejected | RuntimeError::Unavailable => {
                                    PhoneAuthenticationPrompt::Unavailable
                                }
                                _ => PhoneAuthenticationPrompt::Failed,
                            },
                        )
                        .is_ok();
                if !reported {
                    self.retire_phone(&source);
                }
            }
        }
        self.phone_calls.settle_inputs(|local, reply| {
            self.runtime
                .node(local)
                .is_some_and(|node| !node.links().phone_input_active(reply))
        });
        let active = self.runtime.modular_configuration();
        let expired = self
            .phone_calls
            .expired_login_fields(clock.now_ms, |local| {
                let port = local.parse().ok()?;
                Some(
                    active?
                        .scopes
                        .get(&ResourceScope::Port(port))?
                        .commands
                        .language
                        .inactivity_timeout_ms,
                )
            });
        for (source, reply) in expired {
            if self
                .prepare_login_prompt(&source, &reply, PhoneAuthenticationPrompt::Retry)
                .is_err()
            {
                self.retire_phone(&source);
            }
        }
    }

    pub(super) fn private_action(
        &mut self,
        local: &str,
        reply: PeerReply,
        action: rpt_advanced_core::command_language::HostAction,
    ) -> Result<(), RuntimeError> {
        use rpt_advanced_core::{
            command_language::HostAction as H, phone_dtmf::PhoneDtmfAction as P,
        };
        let source = reply.phone_source().ok_or(RuntimeError::Rejected)?.clone();
        if self.phone_calls.local(&source, &reply) != Some(local) {
            return Err(RuntimeError::Rejected);
        }
        self.authorize_phone_owner(local, source.account(), source.account_generation())?;
        match action {
            H::PhoneGrammar(grammar) => {
                let domain = self
                    .runtime
                    .modular_configuration()
                    .ok_or(RuntimeError::Unavailable)?;
                let id = local.parse().map_err(|_| RuntimeError::Rejected)?;
                let port = domain.protocols.port(id).ok_or(RuntimeError::MissingNode)?;
                let profile = port.phone_patch.as_ref().ok_or(RuntimeError::Rejected)?;
                let mailbox = self
                    .phone_calls
                    .mailbox(&source, &reply)
                    .ok_or(RuntimeError::Rejected)?;
                validate_phone_grammar_profile(profile, source.account(), &mailbox.id)?;
                match grammar.as_ref() {
                    P::Attach(None) => self
                        .phone_calls
                        .attach_radio(&source, &reply)
                        .map_err(|_| RuntimeError::Rejected),
                    // Historical grammar actions confer no routing or keying authority.
                    _ => Err(RuntimeError::Unavailable),
                }
            }
            _ => Err(RuntimeError::Rejected),
        }
    }

    fn private_digit(
        &mut self,
        local: &str,
        source: &PhoneSource,
        reply: &PeerReply,
        digit: Digit,
        clock: RuntimeClock,
    ) -> Result<(), RuntimeError> {
        self.authorize_phone_owner(local, source.account(), source.account_generation())?;
        if self.phone_calls.local(source, reply) != Some(local) {
            return Err(RuntimeError::Rejected);
        }
        if reply.phone_authenticated() {
            #[cfg(target_os = "linux")]
            if self.private_voice_phone_digit(source, digit.symbol, digit.received, clock) {
                return Ok(());
            }
            let ready = self
                .runtime
                .node(local)
                .ok_or(RuntimeError::MissingNode)?
                .links()
                .expire_connection_digits(reply, digit.received);
            if !ready.is_empty() {
                for outcome in ready {
                    self.immediate(local, LinkEffect::Digit(outcome), clock)?;
                }
                // Inactivity can enter the private menu before this new symbol.
                #[cfg(target_os = "linux")]
                if self.private_voice_phone_digit(source, digit.symbol, digit.received, clock) {
                    return Ok(());
                }
            }
            if let Some(outcome) = self
                .runtime
                .node(local)
                .ok_or(RuntimeError::MissingNode)?
                .links()
                .phone_digit(source, digit.symbol, digit.received, reply.clone())
            {
                self.immediate(local, LinkEffect::Digit(outcome), clock)?;
            }
            return Ok(());
        }
        let active = self
            .runtime
            .modular_configuration()
            .ok_or(RuntimeError::Rejected)?;
        let port = local.parse().map_err(|_| RuntimeError::Rejected)?;
        let selection = active
            .scopes
            .get(&ResourceScope::Port(port))
            .ok_or(RuntimeError::Rejected)?;
        match self
            .phone_calls
            .login_digit(
                source,
                reply,
                digit,
                selection.commands.language.inactivity_timeout_ms,
            )
            .map_err(|_| RuntimeError::Rejected)?
        {
            Some(crate::phone::LoginField::Password) => {
                self.prepare_login_prompt(source, reply, PhoneAuthenticationPrompt::Password)?;
            }
            Some(crate::phone::LoginField::Submitted(number, pin)) => {
                self.authenticate_phone(source, reply, &number, &pin, clock)?;
            }
            Some(crate::phone::LoginField::Expired) => {
                self.prepare_login_prompt(source, reply, PhoneAuthenticationPrompt::Retry)?;
            }
            Some(crate::phone::LoginField::Retry) => {
                // Account and mailbox existence are intentionally undisclosed.
                self.authenticate_phone(source, reply, "", "", clock)?;
            }
            None => {}
        }
        Ok(())
    }
    /// Verify the currently configured mailbox/PIN against the exact admitted call.
    /// PINs remain borrowed, unlogged and absent from replies, node parsers and grants.
    pub fn authenticate_phone(
        &mut self,
        source: &PhoneSource,
        reply: &PeerReply,
        mailbox: &str,
        pin: &str,
        clock: RuntimeClock,
    ) -> Result<PhoneLogin, RuntimeError> {
        let active = self
            .runtime
            .modular_configuration()
            .ok_or(RuntimeError::Rejected)?;
        #[cfg(target_os = "linux")]
        let voice_access = self.voice_authentication_access();
        let result = {
            let local = self
                .phone_calls
                .local(source, reply)
                .ok_or(RuntimeError::Rejected)?;
            self.authorize_phone_owner(local, source.account(), source.account_generation())?;
            let port: ResourceId = local.parse().map_err(|_| RuntimeError::Rejected)?;
            let selection = active
                .scopes
                .get(&ResourceScope::Port(port))
                .ok_or(RuntimeError::Rejected)?;
            let profile = active
                .protocols
                .port(port)
                .and_then(|port| port.phone_patch.as_ref())
                .ok_or(RuntimeError::Rejected)?;
            let accounts = &self.phone_accounts;
            let credentials = self
                .radio_preparation
                .credentials
                .as_deref()
                .ok_or(RuntimeError::Rejected)?;
            self.phone_calls.authenticate_scoped(
                source,
                reply,
                &selection.mailboxes,
                |record| {
                    let id = record.binding.id;
                    if !accounts.admits_mailbox(port, id)
                        || !profile.settings.allows_mailbox(&record.number)
                    {
                        return None;
                    }
                    #[cfg(target_os = "linux")]
                    if !super::voice::account_current(voice_access.as_deref(), record) {
                        return None;
                    }
                    credentials.get(id, CredentialSlot::Pin)
                },
                (mailbox, pin),
                clock.now_ms,
            )
        }
        .map_err(|_| RuntimeError::Rejected)?;
        #[cfg(test)]
        if crate::fixture::WATCH_PHONE_PCM.load(Ordering::Relaxed) {
            let count = if matches!(result, PhoneLogin::Authenticated) {
                &crate::fixture::PHONE_MAILBOX_VERIFIED
            } else {
                &crate::fixture::PHONE_MAILBOX_REJECTED
            };
            count.fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(target_os = "linux")]
        self.collect_phone_status_edges(clock.now_ms);
        #[cfg(target_os = "linux")]
        if result == PhoneLogin::Authenticated {
            let local = self
                .phone_calls
                .local(source, reply)
                .ok_or(RuntimeError::Rejected)?
                .to_owned();
            let port: ResourceId = local.parse().map_err(|_| RuntimeError::Rejected)?;
            if !self.voice_phone_mailbox_current(port, source, reply) {
                self.retire_phone(source);
                return Ok(PhoneLogin::Closed);
            }
            if self.voice_after_phone_login(&local, reply, clock)? {
                return Ok(result);
            }
        }
        let prompt = match result {
            PhoneLogin::Authenticated => PhoneAuthenticationPrompt::Authenticated,
            PhoneLogin::Retry => PhoneAuthenticationPrompt::Retry,
            PhoneLogin::Closed => {
                self.retire_phone(source);
                return Ok(result);
            }
        };
        if let Err(error) = self.prepare_login_prompt(source, reply, prompt) {
            self.retire_phone(source);
            return Err(error);
        }
        Ok(result)
    }

    /// Coalesce calls on each port and retry busy generations on later turns.
    pub(super) fn poll_phone_attachments(&mut self, clock: RuntimeClock) {
        for (local, mut pending) in self.phone_calls.pending_radio_attachments() {
            self.exclude_active_phone_redirects(&local, clock.now_ms, &mut pending);
            if pending.is_empty() {
                continue;
            }
            match self.try_refresh(&local, clock) {
                Ok(false) => continue,
                Ok(true) => self.exclude_active_phone_redirects(&local, clock.now_ms, &mut pending),
                Err(_) => {}
            }
            if !pending.is_empty() {
                for (source, reply) in self.phone_calls.fail_radio_attachments(&local, &pending) {
                    if self
                        .prepare_login_prompt(&source, &reply, PhoneAuthenticationPrompt::Failed)
                        .is_err()
                    {
                        self.retire_phone(&source);
                    }
                }
            }
        }
    }

    /// An active adapter already owns these exact redirects until each call worker acknowledges.
    fn exclude_active_phone_redirects(
        &mut self,
        local: &str,
        now_ms: u64,
        pending: &mut std::collections::BTreeSet<usize>,
    ) {
        let control = self.runtime.node(local).and_then(|node| {
            node.status(now_ms)
                .active
                .and_then(|generation| node.adapter_control_mut(generation))
        });
        if let Some(control) = control {
            for route in &control.phones {
                pending.remove(&route.grant().identity());
            }
        }
    }

    /// Return only the configured profile of an authenticated, current call.
    pub fn phone_mailbox(&self, source: &PhoneSource, reply: &PeerReply) -> Option<&CallerMailbox> {
        self.phone_calls.mailbox(source, reply)
    }
    pub(super) fn prepare_login_prompt(
        &mut self,
        source: &PhoneSource,
        reply: &PeerReply,
        prompt: PhoneAuthenticationPrompt,
    ) -> Result<(), RuntimeError> {
        let local = self
            .phone_calls
            .local(source, reply)
            .ok_or(RuntimeError::Rejected)?
            .to_owned();
        let stream = self
            .runtime
            .prepare_private_phone_prompt(&local, prompt, reply)?;
        self.phone_calls
            .queue_login_prompt(source, reply, stream, prompt)
            .map_err(|_| RuntimeError::Rejected)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn adopted_mailbox_must_keep_its_exact_binding_and_number() {
        use super::{CallerMailbox, ResourceScope, adopted_mailbox_matches};
        use crate::fixture::station::{LOCAL, SITE, prepare};
        use rpt_advanced_core::config::resources::candidate::ResourceKind;
        use serde_json::json;

        let station = [(LOCAL, "1000", json!({"enabled": false}))];
        let fields = json!({"first_name":"Test","callsign":"N0CALL"});
        let site = (SITE, ResourceKind::Mailbox, "0100", fields.clone());
        let port = LOCAL.parse().unwrap();
        let scope = ResourceScope::Port(port);
        let inherited = prepare(&station, std::slice::from_ref(&site));
        let current = &inherited.runtime().scopes[&scope].mailboxes.effective["0100"];
        let caller = CallerMailbox {
            binding: Some(current.binding.id),
            id: current.number.clone(),
            first_name: current.first_name.clone(),
            callsign: current.callsign.clone(),
        };

        assert!(adopted_mailbox_matches(inherited.runtime(), port, &caller));

        let override_config = prepare(
            &station,
            &[site, (LOCAL, ResourceKind::Mailbox, "0100", fields)],
        );
        let replacement = &override_config.runtime().scopes[&scope].mailboxes.effective["0100"];
        assert_ne!(Some(replacement.binding.id), caller.binding);
        assert!(!adopted_mailbox_matches(
            override_config.runtime(),
            port,
            &caller
        ));

        let removed = prepare(&station, &[]);
        assert!(!adopted_mailbox_matches(removed.runtime(), port, &caller));
    }

    #[test]
    fn phone_redirect_filter_keeps_pending_work_without_a_station_owner() {
        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut host = crate::host::tests::host();
        let expected = std::collections::BTreeSet::from([1]);
        let mut pending = expected.clone();
        host.exclude_active_phone_redirects(
            crate::fixture::station::SECOND_LOCAL,
            10,
            &mut pending,
        );
        assert_eq!(pending, expected);
        assert!(host.fixture_stop(20));
    }
}

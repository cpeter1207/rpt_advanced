//! Whole-candidate DTMF collection on serialized control, before domain admission.
use super::{DigitEvent, DigitOutcome};
use crate::{
    command_language::{CommandLanguage, ProtectedOperand},
    config::resources::candidate::ResourceScope,
    link::PeerReply,
};
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};

const RETURN_TO_PHONE_MENU: &str = "*0";

fn reverse_patch_active(reply: &PeerReply) -> bool {
    reply.phone_authenticated() && reply.phone_media_allowed()
}

/// Shared immutable settings and exact registry owner installed by the node.
pub(crate) struct CommandProfile {
    pub owner: ResourceScope,
    pub public_key: crate::config::resources::PortKey,
    pub network_node: Option<String>,
    pub echo_stations: usize,
    pub route_generation: Option<u64>,
    pub language: Arc<CommandLanguage>,
}

/// A consumed buffer and its originating connection. Raw symbols remain protected through queues.
#[derive(Clone)]
pub struct MappedInput {
    pub(crate) profile: Arc<CommandProfile>,
    pub(crate) symbols: ProtectedOperand<String>,
    _collector: Arc<()>,
    consumed: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) connection: Option<(String, PeerReply)>,
    pub(crate) generation: u64,
}
impl MappedInput {
    /// Whether this completed command came from the port's own receiver.
    pub fn local_receiver(&self) -> bool {
        self.connection.is_none()
    }

    /// Borrow the exact private recipient without exposing the collected command symbols.
    pub fn phone_reply(&self) -> Option<&PeerReply> {
        self.connection
            .as_ref()
            .map(|(_, reply)| reply)
            .filter(|reply| reply.phone_source().is_some())
    }

    /// A disconnected reverse caller may select its private menu or patch, without dispatching
    /// other radio operations before attachment.
    pub fn private_phone_control(&self) -> bool {
        self.phone_reply().is_some()
            && self
                .profile
                .language
                .match_completed(&self.symbols)
                .is_some_and(|matched| {
                    matched.voice_entry() || matched.voice_exit() || matched.phone_attach()
                })
    }

    pub(crate) fn returns_to_phone_menu(&self) -> bool {
        self.symbols.as_str() == RETURN_TO_PHONE_MENU
            && self.phone_reply().is_some_and(reverse_patch_active)
    }

    pub(crate) fn claim(&self) -> bool {
        !self
            .consumed
            .swap(true, std::sync::atomic::Ordering::AcqRel)
    }
}
impl std::fmt::Debug for MappedInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MappedInput")
            .field("owner", &self.profile.owner)
            .finish_non_exhaustive()
    }
}
impl PartialEq for MappedInput {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.profile, &other.profile)
            && self.generation == other.generation
            && self.connection == other.connection
            && self.symbols == other.symbols
    }
}
impl Eq for MappedInput {}

pub(crate) struct MappedCollector {
    pub profile: Arc<CommandProfile>,
    pub generation: u64,
    lifetime: Arc<()>,
    buffer: Zeroizing<String>,
    phone: Option<PeerReply>,
    deadline: Option<u64>,
    overflow: bool,
}
impl MappedCollector {
    pub fn new(profile: Arc<CommandProfile>, generation: u64) -> Self {
        Self {
            profile,
            generation,
            lifetime: Arc::new(()),
            buffer: Zeroizing::new(String::new()),
            phone: None,
            deadline: None,
            overflow: false,
        }
    }
    pub(super) fn with_phone(mut self, phone: Option<PeerReply>) -> Self {
        self.phone = phone;
        self
    }
    pub(super) fn pin(&self) -> Arc<()> {
        self.lifetime.clone()
    }
    pub fn peer_unkey(&self) -> bool {
        self.profile
            .language
            .match_completed(&self.buffer)
            .is_some_and(|m| m.mapping.radio())
    }
    pub fn pending(&self) -> bool {
        self.active() || Arc::strong_count(&self.lifetime) > 1
    }
    pub fn active(&self) -> bool {
        self.deadline.is_some()
    }
    fn finish(&mut self, grant: bool) -> Option<DigitOutcome> {
        self.deadline = None;
        let return_to_menu = self.buffer.as_str() == RETURN_TO_PHONE_MENU
            && self.phone.as_ref().is_some_and(reverse_patch_active);
        if std::mem::take(&mut self.overflow)
            || !return_to_menu
                && self
                    .profile
                    .language
                    .match_completed(&self.buffer)
                    .is_none_or(|matched| matched.mapping.protected && !grant)
        {
            self.buffer.zeroize();
            return None;
        }
        Some(DigitOutcome::Mapped(MappedInput {
            profile: self.profile.clone(),
            generation: self.generation,
            _collector: self.lifetime.clone(),
            symbols: std::mem::take(&mut *self.buffer).into(),
            connection: None,
            consumed: Arc::new(false.into()),
        }))
    }
    /// Submit an exact receiver pad binding through the normal grant and dispatch path
    /// before the first test symbol arrives. Never displace an expired command.
    pub(super) fn feed_receiver(&mut self, event: DigitEvent, grant: bool) -> Option<DigitOutcome> {
        let completed = self.feed(event, grant);
        if completed.is_none() && self.profile.language.starts_pad_test(&self.buffer, grant) {
            return self.finish(grant);
        }
        completed
    }
    pub fn feed(&mut self, event: DigitEvent, grant: bool) -> Option<DigitOutcome> {
        match event {
            DigitEvent::Lost => {
                self.buffer.zeroize();
                self.deadline = None;
                self.overflow = false;
                None
            }
            DigitEvent::Unkey { .. } => self.finish(grant),
            DigitEvent::Digit { digit, .. } if digit == self.profile.language.terminator => {
                self.finish(grant)
            }
            DigitEvent::Digit { digit, now_ms } => {
                let expired = self.deadline.is_some_and(|due| now_ms >= due);
                let completed = if expired { self.finish(grant) } else { None };
                if crate::link::valid_digit(digit) {
                    self.deadline =
                        Some(now_ms.saturating_add(self.profile.language.inactivity_timeout_ms));
                    if !self.overflow {
                        if self.buffer.len() == self.profile.language.maximum_digits {
                            self.buffer.zeroize();
                            self.overflow = true;
                        } else {
                            // Reserve the complete bound before storing any sensitive symbols.
                            if self.buffer.capacity() == 0 {
                                self.buffer
                                    .reserve_exact(self.profile.language.maximum_digits);
                            }
                            self.buffer.push(digit);
                        }
                    }
                }
                completed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::resources::PortKey, link::PeerSignals};

    fn test_profile(language: Arc<CommandLanguage>) -> Arc<CommandProfile> {
        Arc::new(CommandProfile {
            owner: ResourceScope::Port("00000000-0000-4000-8000-000000000001".parse().unwrap()),
            public_key: PortKey::new("repeater"),
            network_node: None,
            echo_stations: 0,
            route_generation: None,
            language,
        })
    }

    #[test]
    fn only_an_authorized_unambiguous_receiver_pad_code_completes_early() {
        use serde_json::json;

        let language = |mappings| {
            let site = json!({"mappings": mappings});
            test_profile(Arc::new(
                CommandLanguage::resolve(&site, &json!({})).unwrap(),
            ))
        };
        let pad = language(json!({"pad_test": {"protected": true}}));
        let mut local = MappedCollector::new(pad.clone(), 1);
        let mut peer = MappedCollector::new(pad, 1);
        let digit = |digit| DigitEvent::Digit { digit, now_ms: 1 };
        for key in "*82".chars() {
            assert!(local.feed_receiver(digit(key), false).is_none());
            assert!(peer.feed(digit(key), true).is_none());
        }
        assert!(local.active());
        let release = DigitEvent::Unkey { now_ms: 2 };
        assert!(local.feed_receiver(release, false).is_none());
        assert!(peer.active());

        let overlap = language(json!({"longer": {
            "command": "*821", "protected": true, "action": "start_pad_test"
        }}));
        let mut local = MappedCollector::new(overlap, 1);
        for key in "*82".chars() {
            assert!(local.feed_receiver(digit(key), true).is_none());
        }
        let Some(DigitOutcome::Mapped(input)) = local.feed_receiver(digit('1'), true) else {
            panic!("the longer binding should complete");
        };
        assert_eq!(input.symbols.as_str(), "*821");
    }

    #[test]
    fn mapped_receipts_distinguish_the_owner_generation_source_and_digits() {
        let language = Arc::new(CommandLanguage::standard());
        let profile = || test_profile(Arc::clone(&language));
        let collect = |profile, generation, digits: &str| {
            let mut collector = MappedCollector::new(profile, generation);
            for digit in digits.chars() {
                assert!(
                    collector
                        .feed(DigitEvent::Digit { digit, now_ms: 0 }, true)
                        .is_none()
                );
            }
            let Some(DigitOutcome::Mapped(input)) =
                collector.feed(DigitEvent::Unkey { now_ms: 1 }, true)
            else {
                panic!("expected a complete link request");
            };
            input
        };

        let first_profile = profile();
        let input = collect(Arc::clone(&first_profile), 1, "*3506315");
        assert_eq!(input, input.clone());
        assert_eq!(input, collect(Arc::clone(&first_profile), 1, "*3506315"));
        assert_ne!(input, collect(profile(), 1, "*3506315"));
        assert_ne!(input, collect(Arc::clone(&first_profile), 2, "*3506315"));
        assert_ne!(input, collect(first_profile, 1, "*3506310"));

        let mut peer = input.clone();
        peer.connection = Some(("2000".into(), PeerSignals::new().reply_target()));
        assert_ne!(input, peer);
        let debug = format!("{input:?}");
        assert!(debug.contains("MappedInput") && debug.contains("owner"));
        assert!(!debug.contains("506315"));
    }

    #[test]
    fn only_an_authenticated_attached_reverse_caller_collects_the_private_menu_return() {
        use crate::link::{PhoneAccountId, PhoneCallId, PhoneSource};

        let source = PhoneSource::new(
            PhoneAccountId::new("account").unwrap(),
            1,
            PhoneCallId::new([1; 16]).unwrap(),
            1,
            1,
        )
        .unwrap();
        let profile = test_profile(Arc::new(CommandLanguage::standard()));
        let collect = |reply| {
            let mut collector =
                MappedCollector::new(Arc::clone(&profile), 1).with_phone(Some(reply));
            for digit in RETURN_TO_PHONE_MENU.chars() {
                assert!(
                    collector
                        .feed(DigitEvent::Digit { digit, now_ms: 0 }, false)
                        .is_none()
                );
            }
            collector.feed(DigitEvent::Unkey { now_ms: 1 }, false)
        };

        let incoming = PeerSignals::for_reverse_phone(source.clone());
        let outgoing = PeerSignals::for_outgoing_phone(source);
        assert!(outgoing.reply_target().phone_media_allowed());
        assert!(collect(outgoing.reply_target()).is_none());
        assert!(collect(incoming.reply_target()).is_none());

        assert!(incoming.authenticate_phone());
        incoming.set_reverse_phone_attachment(false);
        assert!(collect(incoming.reply_target()).is_none());
        incoming.set_reverse_phone_attachment(true);
        let Some(DigitOutcome::Mapped(input)) = collect(incoming.reply_target()) else {
            panic!("expected a return to the attached caller's private menu");
        };
        assert_eq!(input.symbols.as_str(), RETURN_TO_PHONE_MENU);
    }
}

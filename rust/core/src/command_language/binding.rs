//! Longest completed binding and handler-specific conversion, without collection or effects.
use super::{
    Action, ActionError, CommandSource, InvocationContext, MuteTarget, RadioAction, action,
    fields::{Fields, Result},
    prepare_runtime_action, radio,
};
use crate::{command::LinkAction, remote_base_command::parse_remote_command};
use serde_json::{Map, Value};

#[cfg(test)]
thread_local! {
    pub(super) static RETIRE_SOURCE_AFTER_RECHECK: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// A validated complete command binding. The key remains independent of this spelling.
#[derive(Clone)]
pub struct Mapping {
    /// Empty disables this binding even when the parent had a code.
    pub command: String,
    /// An authored switch for this binding, independent of action arguments.
    pub binding_enabled: bool,
    /// This gate augments the domain's existing permissions.
    pub protected: bool,
    /// The built-in phone mute binding belongs to the actual phone source.
    pub phone_only: bool,
    pub(super) decoder: Decoder,
}
#[derive(Clone)]
pub(super) enum Decoder {
    Fixed(Action),
    Link(LinkAction),
    Radio(Option<radio::RadioDecoder>),
    PhoneDial,
    Administration(bool),
    MutePeer,
    MutePhone,
    SendDigit(char),
}

/// Reject credentials and literal input reserved for the actual command source.
pub(super) fn has_source_fields(action: &Map<String, Value>) -> bool {
    action.contains_key("parameter")
        || action.contains_key("code")
        || action.get("pin").is_some_and(|pin| !pin.is_object())
}

impl Mapping {
    pub(super) fn active(&self) -> bool {
        self.binding_enabled && !self.command.is_empty()
    }

    /// Only radio-family commands consume real peer unkey.
    pub(crate) fn radio(&self) -> bool {
        matches!(
            self.decoder,
            Decoder::Radio(_) | Decoder::Fixed(Action::Radio(_))
        )
    }

    pub(super) fn prepare(key: &str, body: &Value) -> Result<Self> {
        let mut obj = body.as_object().ok_or(ActionError::Invalid)?.clone();
        let command = obj
            .remove("command")
            .and_then(|v| {
                v.as_str()
                    .filter(|s| s.len() <= 63 && s.chars().all(crate::link::valid_digit))
                    .map(String::from)
            })
            .ok_or(ActionError::Field("command"))?;
        let protected = obj
            .remove("protected")
            .and_then(|v| v.as_bool())
            .ok_or(ActionError::Field("protected"))?;
        let binding_enabled = match obj.remove("binding_enabled") {
            Some(value) => value
                .as_bool()
                .ok_or(ActionError::Field("binding_enabled"))?,
            None => true,
        };
        obj.remove("binding_name");
        if has_source_fields(&obj) {
            return Err(ActionError::SourceOnly);
        }
        let action = Value::Object(obj);
        let mut f = Fields::new(&action)?;
        let a = f.text("action")?;
        let decoder = match a {
            "unlock_administration" | "lock_administration" => {
                Decoder::Administration(a == "unlock_administration")
            }
            "site_status" if action.get("selector").is_none() => {
                Decoder::Link(LinkAction::SiteStatus)
            }
            "message" if action.get("message").is_none() && action.get("destination").is_none() => {
                Decoder::Link(LinkAction::Message)
            }
            "set_echo_telemetry" if action.get("mode").is_none() => {
                Decoder::Link(LinkAction::EchoTelemetry)
            }
            "radio" if action.get("operation").is_none() => Decoder::Radio(None),
            "phone_dial" => Decoder::PhoneDial,
            "rx_mute_toggle"
                if matches!(action["target"].as_str(), Some("phone_patch" | "peer")) =>
            {
                if f.text("target")? == "peer" {
                    Decoder::MutePeer
                } else {
                    Decoder::MutePhone
                }
            }
            "send_command_digit" => Decoder::SendDigit(f.digit("digit")?),
            _ => {
                if let Some(a) = action::link_action(a, &mut f)?
                    && action::node_action(a)
                {
                    Decoder::Link(a)
                } else {
                    let fixed = prepare_runtime_action(&action);
                    let decoder = match fixed {
                        Ok(p) if matches!(&p.action,Action::Host(h) if h.source_only()) => {
                            return Err(ActionError::SourceOnly);
                        }
                        Ok(p) if matches!(p.action, Action::ScopedLinks(..)) => {
                            return Err(ActionError::SourceOnly);
                        }
                        Ok(p) => Decoder::Fixed(p.action),
                        Err(original) if a == "radio" => {
                            let d = radio::decoder(&mut f).map_err(|e| {
                                if e == ActionError::Field("operation") {
                                    original
                                } else {
                                    e
                                }
                            })?;
                            f.finish().map_err(|_| original)?;
                            Decoder::Radio(Some(d))
                        }
                        Err(e) => return Err(e),
                    };
                    return Ok(Self {
                        command,
                        binding_enabled,
                        protected,
                        phone_only: false,
                        decoder,
                    });
                }
            }
        };
        f.finish()?;
        let phone_only = key == "rx_mute_toggle" && matches!(decoder, Decoder::MutePhone);
        Ok(Self {
            command,
            binding_enabled,
            protected,
            phone_only,
            decoder,
        })
    }
}
/// The complete candidate and exact unmatched tail, before grant checks and argument decoding.
pub struct Completed<'a> {
    /// Winning binding, even if authorization or its decoder subsequently rejects it.
    pub mapping: &'a Mapping,
    /// Unchanged raw tail; an empty tail remains a legitimate decoder input.
    pub parameter: &'a str,
}
impl Completed<'_> {
    /// Recognize the actual remapped voice exit without passing other private digits to commands.
    pub(crate) fn voice_exit(&self) -> bool {
        self.parameter.is_empty()
            && matches!(
                self.mapping.decoder,
                Decoder::Fixed(Action::VoiceMenu { exit: true })
            )
    }

    pub(crate) fn voice_entry(&self) -> bool {
        self.parameter.is_empty()
            && matches!(
                self.mapping.decoder,
                Decoder::Fixed(Action::VoiceMenu { exit: false })
            )
    }

    /// Recognize a configured bare phone-attach binding as a private menu selection.
    pub(crate) fn phone_attach(&self) -> bool {
        self.parameter.is_empty()
            && matches!(self.mapping.decoder, Decoder::Link(LinkAction::Transceive))
    }

    /// Decode the selected transport input. This performs no admission or effects.
    pub fn decode(&self) -> Result<Action> {
        use Decoder as D;
        let p = self.parameter;
        Ok(match &self.mapping.decoder {
            D::Fixed(a) if p.is_empty() => a.clone(),
            D::Fixed(_) => return Err(ActionError::Parameter),
            D::Link(LinkAction::Message | LinkAction::SiteStatus)
                if !crate::config::message_selector_valid(p) =>
            {
                return Err(ActionError::Parameter);
            }
            D::Link(LinkAction::EchoTelemetry) if !matches!(p, "0" | "1" | "2" | "3") => {
                return Err(ActionError::Parameter);
            }
            D::Link(a) => action::link(*a, Some(p))?,
            D::PhoneDial => action::phone_dial(Some(p))?,
            D::Radio(d) => Action::Radio(
                match d {
                    Some(d) => d.decode(p),
                    None => parse_remote_command(p).map(RadioAction::Command),
                }
                .ok_or(ActionError::Parameter)?,
            ),
            D::Administration(unlock) => {
                if p.len() > 63 || !p.bytes().all(|b| b.is_ascii_digit()) || *unlock && p.is_empty()
                {
                    return Err(ActionError::Parameter);
                }
                Action::Administration(*unlock, (!p.is_empty()).then(|| p.into()))
            }
            D::MutePeer => Action::Mute(MuteTarget::Peer(action::node(Some(p))?)),
            D::MutePhone => Action::Mute(MuteTarget::PhonePatch((!p.is_empty()).then(|| p.into()))),
            D::SendDigit(d) => Action::SendCommandDigit(action::node(Some(p))?, (*d).into()),
        })
    }
    /// Recheck exact-source eligibility and entry protection before invoking the domain owner.
    /// The caller derives grant and radio-owner presence from its current control state.
    pub fn admit(
        &self,
        context: &InvocationContext,
        live_grant: bool,
        radio_enabled: bool,
        injected: bool,
    ) -> Result<super::Invocation> {
        let mut context = context.clone();
        context.requires_grant |= self.mapping.protected;
        context.recheck(live_grant)?;
        let source = &context.source;
        #[cfg(test)]
        if RETIRE_SOURCE_AFTER_RECHECK.replace(false)
            && let CommandSource::Connection { reply, .. } = source
        {
            reply.retire();
        }
        let phone = matches!(source,CommandSource::Connection{reply:r,..} if r.phone_source().is_some() && r.phone_authenticated());
        let actual = matches!(
            source,
            CommandSource::Receiver | CommandSource::Connection { .. }
        );
        if matches!(source,CommandSource::Connection{reply:r,..} if r.ended() || r.phone_source().is_some() && !r.phone_authenticated())
            || self.mapping.phone_only && !phone
            || !radio_enabled && self.mapping.radio()
            || matches!(self.mapping.decoder, Decoder::Fixed(Action::PadTest))
                && (injected || !matches!(source, CommandSource::Receiver))
            || matches!(self.mapping.decoder, Decoder::Administration(_))
                && (!actual
                    || injected
                        && (!self.parameter.is_empty()
                            || matches!(self.mapping.decoder, Decoder::Administration(true))))
        {
            return Err(ActionError::SourceOnly);
        }
        // Bare transceive reattaches the caller to the owning port. A supplied
        // destination uses the same port's normal link operation.
        let action = match (&self.mapping.decoder, phone, injected) {
            (Decoder::Link(LinkAction::Transceive), true, false) if self.parameter.is_empty() => {
                Action::Host(super::HostAction::PhoneGrammar(std::sync::Arc::new(
                    crate::phone_dtmf::PhoneDtmfAction::Attach(None),
                )))
            }
            (Decoder::Link(LinkAction::Command) | Decoder::SendDigit(_), true, _) => {
                return Err(ActionError::SourceOnly);
            }
            _ => self.decode()?,
        };
        action.check_scope(&context)?;
        context.check_action(&action)?;
        if matches!(action, Action::Maintenance(_))
            && !matches!(source, CommandSource::Management(_) | CommandSource::Host)
        {
            return Err(ActionError::SourceOnly);
        }
        Ok(super::Invocation {
            context,
            action,
            parameter: Some(self.parameter.into()),
            origin: super::ParameterOrigin::Dtmf,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode(mapping: &Mapping, parameter: &str) -> Result<Action> {
        Completed { mapping, parameter }.decode()
    }

    #[test]
    fn mappings_reject_invalid_metadata_and_source_owned_operations() {
        for (body, error) in [
            (json!([]), ActionError::Invalid),
            (
                json!({"action":"announce_time","command":"é","protected":false}),
                ActionError::Field("command"),
            ),
            (
                json!({"action":"announce_time","command":"A".repeat(64),"protected":false}),
                ActionError::Field("command"),
            ),
            (
                json!({"action":"announce_time","command":"A","protected":"no"}),
                ActionError::Field("protected"),
            ),
            (
                json!({"action":"announce_time","command":"A","protected":false,"binding_enabled":0}),
                ActionError::Field("binding_enabled"),
            ),
            (
                json!({"action":"actual_receiver_unkey","command":"A","protected":false}),
                ActionError::SourceOnly,
            ),
            (
                json!({"action":"disconnect_all","link_type":"allstarlink","command":"A","protected":true}),
                ActionError::SourceOnly,
            ),
            (
                json!({"action":"radio","operation":"set_frequency","timing":{},"command":"A","protected":true}),
                ActionError::Field("frequency_mhz"),
            ),
        ] {
            assert_eq!(Mapping::prepare("example", &body).err(), Some(error));
        }
    }

    #[test]
    fn each_keypad_binding_interprets_only_its_own_parameter() {
        let language = super::super::CommandLanguage::resolve(&json!({}), &json!({"mappings":{
            "remote_digit":{"action":"send_command_digit","digit":"D","command":"A","protected":true},
            "recorded_message":{"action":"message","command":"B","protected":false},
            "site_reading":{"action":"site_status","command":"C","protected":false},
            "peer_mute":{"action":"rx_mute_toggle","target":"peer","command":"D","protected":true},
        }})).unwrap();
        let mappings = &language.mappings;
        assert!(
            matches!(decode(&mappings["remote_digit"], "506315"), Ok(Action::SendCommandDigit(node, digit)) if node.as_str() == "506315" && *digit == 'D')
        );
        assert_eq!(
            decode(&mappings["remote_digit"], "").err(),
            Some(ActionError::Parameter)
        );
        for (binding, action) in [
            ("recorded_message", LinkAction::Message),
            ("site_reading", LinkAction::SiteStatus),
        ] {
            assert!(
                matches!(decode(&mappings[binding], "12"), Ok(Action::Link(command)) if command.action == action && command.node.as_str() == "12")
            );
            for invalid in ["", "001", "A1"] {
                assert_eq!(
                    decode(&mappings[binding], invalid).err(),
                    Some(ActionError::Parameter)
                );
            }
        }
        assert!(
            matches!(decode(&mappings["peer_mute"], "3009999"), Ok(Action::Mute(MuteTarget::Peer(node))) if node.as_str() == "3009999")
        );
        assert_eq!(
            decode(&mappings["peer_mute"], "300ABCD").err(),
            Some(ActionError::Parameter)
        );
        assert!(
            matches!(decode(&mappings["rx_mute_toggle"], "2742"), Ok(Action::Mute(MuteTarget::PhonePatch(Some(caller)))) if caller.as_str() == "2742")
        );
        assert!(matches!(
            decode(&mappings["admin_lock"], ""),
            Ok(Action::Administration(false, None))
        ));
        assert!(
            matches!(decode(&mappings["admin_unlock"], "0123"), Ok(Action::Administration(true, Some(code))) if code.as_str() == "0123")
        );
        for invalid in ["", "12A", "1".repeat(64).as_str()] {
            assert_eq!(
                decode(&mappings["admin_unlock"], invalid).err(),
                Some(ActionError::Parameter)
            );
        }
    }
}

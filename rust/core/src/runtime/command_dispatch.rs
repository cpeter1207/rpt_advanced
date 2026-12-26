//! Execute prepared actions on the same serialized owners used by the product host.
use super::*;
use crate::{
    command_language::{
        Action, CommandSource, Invocation, InvocationContext, ParameterOrigin, RadioAction,
    },
    config::resources::candidate::{ResourceId, ResourceScope},
    runtime::dtmf::{CommandProfile, MappedInput},
};

use std::borrow::Cow;

pub(super) struct CommandMessages {
    messages: Arc<crate::config::resources::profiles::public_messages::ScopedMessages>,
    fixed: Arc<std::collections::BTreeMap<String, crate::composition::Composition>>,
    pub(super) port: super::super::MessagePortIdentity,
    selectors: std::collections::BTreeMap<String, String>,
}
impl CommandMessages {
    fn recipe(&self, text: &str) -> Result<Cow<'_, crate::composition::Composition>, RuntimeError> {
        self.fixed
            .get(text)
            .or_else(|| self.messages.recipes.get(text))
            .map_or_else(
                || {
                    self.messages
                        .compile_inline(text, crate::composition::MorseRequirement::Optional)
                        .map(Cow::Owned)
                        .map_err(|_| RuntimeError::Rejected)
                },
                |recipe| Ok(Cow::Borrowed(recipe)),
            )
    }
}

pub(super) struct PreparedCommands {
    profile: Arc<CommandProfile>,
    messages: CommandMessages,
    scheduler: EventScheduler,
}

impl PreparedCommands {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new<A: Send, C: Send>(
        registered: &crate::config::resources::profiles::ResolvedProtocolPort,
        commands: &crate::config::resources::commands::ScopedCommands,
        messages: Arc<crate::config::resources::profiles::public_messages::ScopedMessages>,
        fixed: Arc<std::collections::BTreeMap<String, crate::composition::Composition>>,
        events: &crate::config::resources::events::ScopedEvents,
        previous: Option<&RuntimeNode<A, C>>,
        generation: u64,
        route_generation: Option<u64>,
    ) -> Result<Self, RuntimeError> {
        let owner = commands.scope;
        let prior = previous
            .filter(|node| node.programs.owner == Some(owner))
            .and_then(|n| n.programs.scheduler.as_ref());
        let generation = match prior {
            Some(scheduler) => scheduler
                .generation()
                .checked_add(1)
                .ok_or(RuntimeError::Preparation)?
                .max(generation),
            None => generation,
        };
        let mut scheduler = EventScheduler::from_profiles(generation, events, None)
            .map_err(|_| RuntimeError::Preparation)?;
        scheduler.bind_warning_routes(|command| warning_route(&commands.language, &command.key));
        let selectors = messages
            .effective
            .iter()
            .filter_map(|(name, (_, body))| {
                body.get("dtmf_id")?
                    .as_str()
                    .filter(|selector| !selector.is_empty())
                    .map(|selector| (selector.to_owned(), name.clone()))
            })
            .collect();
        Ok(Self {
            profile: Arc::new(CommandProfile {
                owner,
                public_key: registered.key.clone(),
                route_generation,
                echo_stations: registered
                    .echolink
                    .as_ref()
                    .filter(|p| p.settings.enabled)
                    .map_or(0, |p| p.settings.max_stations as usize),
                network_node: registered
                    .allstarlink
                    .as_ref()
                    .and_then(|p| p.settings.node_number)
                    .map(|n| n.to_string()),
                language: Arc::clone(&commands.language),
            }),
            messages: CommandMessages {
                messages,
                fixed,
                selectors,
                port: registered.into(),
            },
            scheduler,
        })
    }

    pub(super) fn install<A: Send, C: Send>(
        mut self,
        node: &mut RuntimeNode<A, C>,
        clock: RuntimeClock,
        activity: super::super::scheduler::ReceiveActivity,
    ) {
        node.programs.generation = None;
        // Physical adoption may take several passes while the incumbent still runs.
        // Copy its latest work while the queue is still available to settle its tickets.
        if let Some(previous) = &node.programs.scheduler {
            self.scheduler.retain_calendar_progress(previous);
        }
        let pending = self.scheduler.activate(clock, activity).is_err();
        let generation = self.scheduler.generation();
        node.programs.activate_scheduler(self.scheduler, pending);
        node.programs.generation =
            Some(super::super::generation::ScopedGeneration::new(generation));
        node.programs.owner = Some(self.profile.owner);
        node.command_messages = Some(self.messages);
        node.links.install_profile(self.profile, generation);
    }
}

impl<A: Send, C: Send> RuntimeNode<A, C> {
    /// Obtain the current port command generation independently of its audio routing.
    pub fn command_work(&self) -> Option<Arc<GenerationWork>> {
        self.programs.generation.as_ref().map(|g| g.0.clone())
    }
    /// The authenticated ASL account used on the wire. A registered port may lack an account.
    pub fn network_account(&self) -> Option<&str> {
        self.links.command_profile()?.network_node.as_deref()
    }
}

/// Provenance and admission deadline for a cooperative command step.
#[derive(Clone, Copy)]
pub(super) struct ProgramStep<'a> {
    pub(super) deadline: Option<u64>,
    pub(super) ticket: Option<&'a super::super::scheduler::EventTicket>,
    pub(super) rf_response: bool,
}

enum MessageTrigger<'a> {
    None,
    Operator,
    Scheduled(&'a super::super::scheduler::EventTicket),
    Connection(&'a crate::link::PeerReply),
}

impl<A: Send, C: Send> RuntimeNode<A, C> {
    pub(super) fn forecast_event_speech(
        &self,
        clock: RuntimeClock,
    ) -> Vec<crate::media::SpeechSource> {
        let (Some(source), Some(profile), Some(scheduler)) = (
            &self.command_messages,
            self.links.command_profile(),
            &self.programs.scheduler,
        ) else {
            return Vec::new();
        };
        let language = &profile.language;
        let catalog = &source.messages.catalog;
        let mut speech = Vec::new();
        for upcoming in scheduler.forecast_events(clock) {
            let (Ok(mut values), Some(commands)) = (
                self.message_values(clock, catalog),
                language.macros.get(&upcoming.command.key),
            ) else {
                continue;
            };
            if !matches!(
                capture_event_message(&upcoming, catalog, &mut values, clock),
                Ok(true)
            ) {
                continue;
            }
            // Scheduled macros already share the generation's checked static recipes.
            let recipes =
                super::command_program::macro_actions(language, commands).filter_map(|action| {
                    match action {
                        Action::Message(text, _) => source.fixed.get(text),
                        _ => None,
                    }
                });
            for program in recipes.filter_map(|recipe| recipe.prepare(catalog, &values).ok()) {
                speech.extend(program.primary.into_iter().filter_map(|item| item.speech));
            }
        }
        speech
    }

    /// Determine whether an admitted action has an on-air response before a macro waits.
    pub(super) fn action_expects_rf_reply(&self, action: &Action, source: &CommandSource) -> bool {
        use crate::command_language::{Destination, HostAction};
        use crate::controller::PlaybackDestination;
        match action {
            Action::Message(_, destination) => *destination != Destination::Peers,
            Action::Host(HostAction::LinkStatus) => true,
            Action::PhoneDial(_) | Action::Radio(RadioAction::Command(_)) => {
                matches!(source, CommandSource::Receiver)
            }
            Action::Link(link) => match link.action {
                LinkAction::Message => self.command_messages.as_ref().is_some_and(|messages| {
                    messages
                        .selectors
                        .get(link.node.as_str())
                        .and_then(|name| messages.recipe(name).ok())
                        .is_some_and(|recipe| {
                            recipe.settings_for(None).playback.destination
                                != PlaybackDestination::Peers
                        })
                }),
                LinkAction::SiteStatus => {
                    let messages = &self.control.messages;
                    let index = messages
                        .site_selectors
                        .get(link.node.as_str())
                        .copied()
                        .unwrap_or(messages.site_unavailable);
                    messages.items[index]
                        .playback()
                        .is_none_or(|(policy, _)| policy.destination != PlaybackDestination::Peers)
                }
                LinkAction::Status
                | LinkAction::FullStatus
                | LinkAction::LastKeyed
                | LinkAction::Time
                | LinkAction::Monitor
                | LinkAction::Transceive
                | LinkAction::LocalMonitor
                | LinkAction::PermanentMonitor
                | LinkAction::PermanentTransceive
                | LinkAction::PermanentLocalMonitor
                | LinkAction::Disconnect
                | LinkAction::DisconnectPermanent
                | LinkAction::DisconnectAll
                | LinkAction::DisconnectPermanentAll
                | LinkAction::DisconnectNonPermanentAll => true,
                _ => false,
            },
            _ => false,
        }
    }

    fn queue_command_message(
        &mut self,
        text: &str,
        audience: Option<crate::controller::PlaybackDestination>,
        configured_audience: bool,
        reply: Option<crate::link::PeerReply>,
        clock: RuntimeClock,
        trigger: MessageTrigger<'_>,
    ) -> Result<LinkEffect, RuntimeError> {
        use crate::controller::PreparedMedia;
        let source = self
            .command_messages
            .as_ref()
            .ok_or(RuntimeError::Unavailable)?;
        let recipe = source.recipe(text)?;
        if reply.as_ref().is_some_and(crate::link::PeerReply::ended) {
            return Err(RuntimeError::Rejected);
        }
        let settings = recipe.settings_for(None);
        let audience = audience.unwrap_or(settings.playback.destination);
        let phone = reply.as_ref().is_some_and(|r| r.phone_source().is_some());
        // The trigger is classified from the source before either message path.
        // Connections, including private phone callers, use their own trigger.
        let operator = matches!(trigger, MessageTrigger::Operator)
            && audience != crate::controller::PlaybackDestination::Peers;
        let _wait = operator.then(|| self.control.telemetry.begin_operator_work());
        if (reply.is_none() || configured_audience && !phone)
            && audience == crate::controller::PlaybackDestination::Peers
            && !self
                .links
                .manager()
                .snapshot()
                .iter()
                .any(|p| !p.ended && !p.retrying && p.mode.transmits())
        {
            return Ok(LinkEffect::None);
        }
        let mut values = self.message_values(clock, &source.messages.catalog)?;
        let warning_ticket = match &trigger {
            MessageTrigger::Scheduled(ticket) if ticket.warning_boundary.is_some() => Some(*ticket),
            _ => None,
        };
        let warning_remaining = warning_ticket
            .and_then(|ticket| ticket.warning_boundary.as_ref())
            .map(|boundary| {
                u64::try_from(boundary.due.saturating_sub(clock.wall_seconds))
                    .unwrap_or_default()
                    .saturating_mul(1_000)
                    .saturating_sub(u64::from(clock.wall_subsecond_ms))
            });
        match trigger {
            MessageTrigger::None | MessageTrigger::Operator => {}
            MessageTrigger::Scheduled(ticket) => {
                if !capture_event_message(ticket, &source.messages.catalog, &mut values, clock)? {
                    return Ok(LinkEffect::None);
                }
            }
            MessageTrigger::Connection(reply) => values.event = self.command_message_event(reply),
        }
        self.control.telemetry.reclaim().for_each(drop);
        if !phone && !self.control.telemetry.can_queue_status() {
            return Err(RuntimeError::Busy);
        }
        let program = recipe
            .prepare(&source.messages.catalog, &values)
            .map_err(|_| RuntimeError::Preparation)?;
        let stream = self
            .control
            .media_session
            .as_mut()
            .ok_or(RuntimeError::Unavailable)?
            .register_program(program, true)
            .map_err(|_| RuntimeError::Preparation)?;
        if phone {
            return Ok(LinkEffect::PrivatePhoneMedia(
                reply.expect("private caller"),
                stream,
            ));
        }
        let mut policy = settings.playback;
        policy.destination = audience;
        let mut delivery = settings.delivery;
        if let Some(remaining_ms) = warning_remaining {
            delivery.maximum_wait_ms = delivery.maximum_wait_ms.min(remaining_ms);
            // After its boundary a warning is obsolete, even as a Morse reply.
            delivery.expiry = crate::controller::PoliteExpiry::Skip;
        }
        let deadline = self
            .control
            .activity
            .current_sample()
            .saturating_add(delivery.maximum_wait_ms.saturating_mul(48));
        let stream = if let Some(ticket) = warning_ticket {
            self.control
                .telemetry
                .prepare_warning(
                    crate::controller::WarningRecipe {
                        composition: recipe.into_owned(),
                        ticket: ticket.clone(),
                    },
                    stream,
                    clock.wall_seconds,
                )
                .map_err(|_| RuntimeError::Preparation)?
        } else {
            stream
        };
        let prepared = PreparedMedia::new_stream(stream)
            .map_err(|_| RuntimeError::Preparation)?
            .with_playback_policy(policy)
            .with_delivery(deadline, delivery);
        let prepared = if configured_audience {
            prepared.wait_for_unkey(reply)
        } else {
            prepared.reply_to(reply)
        };
        let prepared = if operator {
            prepared.with_command_response()
        } else {
            prepared
        };
        self.control
            .telemetry
            .queue_prepared_status(prepared)
            .then_some(LinkEffect::None)
            .ok_or(RuntimeError::Busy)
    }
    pub(super) fn refresh_warning(
        &mut self,
        warning: &crate::controller::WarningRecipe,
        initial: Option<Box<dyn crate::audio::PcmStreamReader>>,
        clock: RuntimeClock,
    ) -> Result<Box<dyn crate::audio::PcmStreamReader>, RuntimeError> {
        if warning
            .ticket
            .warning_boundary
            .as_ref()
            .is_some_and(|boundary| clock.wall_seconds >= boundary.due)
        {
            return Err(RuntimeError::Rejected);
        }
        if let Some(stream) = initial {
            return Ok(stream);
        }
        let catalog = &self
            .command_messages
            .as_ref()
            .ok_or(RuntimeError::Unavailable)?
            .messages
            .catalog;
        let mut values = self.message_values(clock, catalog)?;
        // The deadline check above also protects the cached stream on its first use.
        // This invocation has the same immutable ticket and captured wall time.
        capture_event_message(&warning.ticket, catalog, &mut values, clock)?;
        let program = warning
            .composition
            .prepare(catalog, &values)
            .map_err(|_| RuntimeError::Preparation)?;
        self.control
            .media_session
            .as_mut()
            .ok_or(RuntimeError::Unavailable)?
            .register_program(program, true)
            .map_err(|_| RuntimeError::Preparation)
    }
}

fn capture_event_message(
    ticket: &super::super::scheduler::EventTicket,
    catalog: &MessageCatalog,
    values: &mut super::super::MessageValueSnapshot,
    clock: RuntimeClock,
) -> Result<bool, RuntimeError> {
    use super::super::scheduler::EventWork;
    let kind = match ticket.kind {
        EventWork::Start => "start",
        EventWork::End => "end",
        EventWork::StartWarning(_) => "start_warning",
        EventWork::EndWarning(_) => "end_warning",
    };
    values.event = Some(super::super::MessageEventIdentity {
        kind: kind.into(),
        peer_protocol: None,
        peer_number: None,
        peer_callsign: None,
    });
    let Some(boundary) = &ticket.warning_boundary else {
        return Ok(true);
    };
    let seconds = boundary.due.saturating_sub(clock.wall_seconds);
    if seconds <= 0 {
        return Ok(false);
    }
    let mut duration = catalog
        .format_duration(seconds as u64, values.civil)
        .map_err(|_| RuntimeError::Preparation)?;
    duration.tts = format!("\u{2068}{}\u{2069}", duration.tts);
    values.time_remaining = Some(MessageArgument::Forms(duration.clone()));
    let Some((target, connecting)) = &boundary.route else {
        return Ok(true);
    };
    let target = target.as_str();
    values.capture_builtin(&Message::ScheduledLinkChange {
        target,
        connecting: *connecting,
        time_remaining: &duration.text,
    });
    let args = values
        .builtin
        .get_mut("scheduled-link-change")
        .expect("captured request");
    args.insert("time_remaining".into(), MessageArgument::Forms(duration));
    args.insert(
        "target".into(),
        MessageArgument::Forms(MessageForms {
            text: target.to_owned(),
            tts: render::telemetry_speech(target, &[target]),
            morse: target.to_owned(),
        }),
    );
    Ok(true)
}

// A generic warning can name one unambiguous authored route. Dynamic expansion
// and multiple routes retain only their real event and deadline arguments.
fn warning_route(
    language: &crate::command_language::CommandLanguage,
    key: &str,
) -> Option<(crate::command_language::ProtectedOperand<String>, bool)> {
    let mut stack = vec![language.macros.get(key)?.iter()];
    let mut remaining = language.limits.max_actions;
    let mut route = None;
    while let Some(actions) = stack.last_mut() {
        let Some(action) = actions.next() else {
            stack.pop();
            continue;
        };
        remaining = remaining.checked_sub(1)?;
        match &action.action {
            Action::CallMacro(child) => stack.push(language.macros.get(child)?.iter()),
            Action::ExecuteDtmf(_) => return None,
            Action::Link(command) => {
                use LinkAction::*;
                let connecting = match command.action {
                    Monitor
                    | Transceive
                    | LocalMonitor
                    | PermanentMonitor
                    | PermanentTransceive
                    | PermanentLocalMonitor => true,
                    Disconnect | DisconnectPermanent => false,
                    DisconnectAll
                    | DisconnectPermanentAll
                    | DisconnectNonPermanentAll
                    | ReconnectAll
                    | ReconnectPermanentAll => return None,
                    _ => continue,
                };
                let next = (&command.node, connecting);
                if route.is_some_and(|old| old != next) {
                    return None;
                }
                route = Some(next);
            }
            _ => {}
        }
    }
    route.map(|(target, connecting)| (target.clone(), connecting))
}
impl<A: Send, C: Send> Runtime<A, C> {
    /// Submit an authenticated management action to the exact registry-bound running port.
    /// Ingress identity and grant state come only from their own live owners.
    pub fn management_action(
        &mut self,
        port: ResourceId,
        principal: &str,
        action: &crate::command_language::PreparedAction,
        clock: RuntimeClock,
    ) -> Result<(String, LinkEffect), RuntimeError> {
        let node = self
            .nodes
            .iter_mut()
            .find(|n| {
                n.links
                    .command_profile()
                    .is_some_and(|p| p.owner == ResourceScope::Port(port))
            })
            .ok_or(RuntimeError::MissingNode)?;
        let name = node.name.clone();
        let context = InvocationContext {
            owner: ResourceScope::Port(port),
            source: CommandSource::Management(principal.into()),
            generation: node.command_work().ok_or(RuntimeError::Rejected)?,
            requires_grant: false,
            authorization: None,
        };
        let invocation = action
            .admit(&context, false)
            .map_err(|_| RuntimeError::Rejected)?;
        let effect = self.dispatch_action(&name, invocation, clock, None)?;
        Ok((name, effect))
    }

    /// Execute the invocation admitted by the durable management coordinator on
    /// its captured registry owner and generation. Replay remains owned by that coordinator.
    pub fn management_invocation(
        &mut self,
        invocation: Invocation,
        clock: RuntimeClock,
    ) -> Result<(String, LinkEffect), RuntimeError> {
        if !matches!(&invocation.context.source,CommandSource::Management(principal) if !principal.is_empty())
        {
            return Err(RuntimeError::Rejected);
        }
        if let ResourceScope::Site(id) = invocation.context.owner {
            let name = id.to_string();
            let current = self.site_work(&name).ok_or(RuntimeError::MissingNode)?;
            if !current.same_owner(&invocation.context.generation)
                || invocation.context.recheck(false).is_err()
            {
                return Err(RuntimeError::Rejected);
            }
            let Action::Site(command) = invocation.action else {
                return Err(RuntimeError::Rejected);
            };
            let permit = super::super::dtmf::ActionPermit {
                source: invocation.context.source,
                receiver: false,
                rf_response: false,
                generation: invocation.context.generation,
                grant: None,
                reply: None,
                deadline: None,
            };
            return Ok((name, LinkEffect::SiteCommand(command, permit)));
        }
        let local = self
            .nodes
            .iter()
            .find(|node| {
                node.links
                    .command_profile()
                    .is_some_and(|p| p.owner == invocation.context.owner)
            })
            .ok_or(RuntimeError::MissingNode)?
            .name
            .clone();
        let effect = self.dispatch_action(&local, invocation, clock, None)?;
        Ok((local, effect))
    }
    /// Admit an equipment-triggered macro on its real radio target and original caller authority.
    pub fn equipment_macro(
        &mut self,
        local: &str,
        name: &str,
        permit: Option<&super::super::dtmf::ActionPermit>,
        clock: RuntimeClock,
    ) -> Result<LinkEffect, RuntimeError> {
        let node = self.node(local).ok_or(RuntimeError::MissingNode)?;
        let owner = node
            .links
            .command_profile()
            .ok_or(RuntimeError::Rejected)?
            .owner;
        let active = node.command_work().ok_or(RuntimeError::Rejected)?;
        let context = match permit {
            Some(token)
                if token.current(Some(clock.now_ms)) && active.same_owner(&token.generation) =>
            {
                InvocationContext {
                    owner,
                    generation: token.generation.clone(),
                    source: token.source.clone(),
                    requires_grant: token.grant.is_some(),
                    authorization: None,
                }
            }
            Some(_) => return Err(RuntimeError::Rejected),
            None => InvocationContext {
                owner,
                generation: active,
                source: CommandSource::Host,
                requires_grant: false,
                authorization: None,
            },
        };
        self.dispatch_action(
            local,
            Invocation {
                context,
                action: Action::CallMacro(name.to_owned()),
                parameter: None,
                origin: ParameterOrigin::Typed,
            },
            clock,
            permit.map(|permit| ProgramStep {
                deadline: permit.deadline,
                ticket: None,
                rf_response: permit.rf_operator(),
            }),
        )
    }

    /// Inspect just the two private-menu control commands against the current port binding.
    /// Authentication digits must never reach the ordinary operational command dispatcher.
    pub fn voice_menu_command(
        &mut self,
        local: &str,
        digits: &str,
        reply: Option<&crate::link::PeerReply>,
        now: u64,
    ) -> Option<bool> {
        let node = self.node(local)?;
        let profile = node.links.command_profile()?.clone();
        let complete = profile.language.match_completed(digits)?;
        if complete.mapping.phone_only && reply.is_none() {
            return None;
        }
        if complete.mapping.protected {
            // Use the already-admitted source's unlock state; mailbox access is independent.
            let source = reply.map_or(CommandSource::Receiver, |reply| CommandSource::Connection {
                origin: reply
                    .phone_source()
                    .expect("exact phone source")
                    .call_id()
                    .to_string(),
                reply: reply.clone(),
            });
            if !node.links.command_source(&source)?.admin_unlocked(now) {
                return None;
            }
        }
        if complete.voice_exit() {
            Some(true)
        } else if reply.is_some() && complete.phone_attach() {
            Some(false)
        } else {
            None
        }
    }

    /// Admit a consumed DTMF buffer against its exact current generation, scope, source and grant.
    pub fn dispatch_mapping(
        &mut self,
        local: &str,
        input: MappedInput,
        clock: RuntimeClock,
    ) -> Result<LinkEffect, RuntimeError> {
        let (effect, _) = self.dispatch_mapping_feedback(local, input, clock)?;
        effect.map(|effect| match effect {
            LinkEffect::SpecificReplyQueued => LinkEffect::None,
            effect => effect,
        })
    }

    /// Distinguish an admitted command's result from an admission rejection.
    /// The flag identifies actions whose successful response belongs to another path.
    pub fn dispatch_mapping_feedback(
        &mut self,
        local: &str,
        input: MappedInput,
        clock: RuntimeClock,
    ) -> Result<(Result<LinkEffect, RuntimeError>, bool), RuntimeError> {
        let node = self.node(local).ok_or(RuntimeError::MissingNode)?;
        if !input.claim()
            || node
                .command_work()
                .is_none_or(|g| g.id() != input.generation)
            || !node
                .links
                .command_profile()
                .is_some_and(|p| Arc::ptr_eq(p, &input.profile))
        {
            return Err(RuntimeError::Rejected);
        }
        let source =
            input
                .connection
                .as_ref()
                .map_or(CommandSource::Receiver, |(origin, reply)| {
                    CommandSource::Connection {
                        origin: origin.clone(),
                        reply: reply.clone(),
                    }
                });
        let context = InvocationContext {
            owner: input.profile.owner,
            generation: node.command_work().ok_or(RuntimeError::Rejected)?,
            source,
            requires_grant: false,
            authorization: None,
        };
        let commands = node
            .links
            .command_source(&context.source)
            .ok_or(RuntimeError::Rejected)?;
        let invocation = if input.returns_to_phone_menu() {
            context.recheck(false).map_err(|_| RuntimeError::Rejected)?;
            Invocation {
                context,
                action: Action::VoiceMenu { exit: false },
                parameter: None,
                origin: ParameterOrigin::Dtmf,
            }
        } else {
            input
                .profile
                .language
                .match_completed(&input.symbols)
                .ok_or(RuntimeError::Rejected)?
                .admit(
                    &context,
                    commands.admin_unlocked(clock.now_ms),
                    commands.radio_enabled(),
                    false,
                )
                .map_err(|_| RuntimeError::Rejected)?
        };
        let specific = match &invocation.action {
            Action::PadTest | Action::Message(..) | Action::VoiceMenu { .. } => true,
            Action::Link(command) => command.action == LinkAction::Message,
            _ => false,
        };
        Ok((
            self.dispatch_action(local, invocation, clock, None),
            specific,
        ))
    }
    pub(super) fn dispatch_action(
        &mut self,
        local: &str,
        invocation: Invocation,
        clock: RuntimeClock,
        sequence: Option<ProgramStep<'_>>,
    ) -> Result<LinkEffect, RuntimeError> {
        let node = self.node(local).ok_or(RuntimeError::MissingNode)?;
        if node
            .links
            .command_profile()
            .is_none_or(|p| p.owner != invocation.context.owner)
            || node
                .command_work()
                .is_none_or(|work| !work.same_owner(&invocation.context.generation))
        {
            return Err(RuntimeError::Rejected);
        }
        let source = &invocation.context.source;
        let mut commands = node.links.command_source(source);
        let grant = commands
            .as_deref_mut()
            .is_some_and(|c| c.admin_unlocked(clock.now_ms));
        invocation
            .context
            .recheck(grant)
            .map_err(|_| RuntimeError::Rejected)?;
        let dtmf = invocation.origin == ParameterOrigin::Dtmf;
        let operator = sequence.map_or_else(
            || {
                matches!(source, CommandSource::Receiver)
                    || dtmf && matches!(source, CommandSource::Management(_))
            },
            |step| step.rf_response,
        );
        let mut permit = super::super::dtmf::ActionPermit {
            source: source.clone(),
            receiver: matches!(source, CommandSource::Receiver),
            rf_response: operator,
            reply: match source {
                CommandSource::Connection { reply, .. } => Some(reply.clone()),
                _ => None,
            },
            generation: invocation.context.generation.clone(),
            grant: if invocation.context.requires_grant {
                Some(
                    commands
                        .as_deref()
                        .ok_or(RuntimeError::Rejected)?
                        .grant_deadline(),
                )
            } else {
                None
            },
            deadline: sequence.and_then(|step| step.deadline),
        };
        let message_trigger = match (sequence.and_then(|step| step.ticket), source) {
            (Some(ticket), _) => MessageTrigger::Scheduled(ticket),
            (None, CommandSource::Connection { reply, .. }) => MessageTrigger::Connection(reply),
            (None, _) if operator => MessageTrigger::Operator,
            (None, _) => MessageTrigger::None,
        };
        let mut op = match invocation.action {
            Action::VoiceMenu { exit } => {
                let actual = matches!(source, CommandSource::Receiver)
                    || permit
                        .reply
                        .as_ref()
                        .is_some_and(|reply| reply.phone_authenticated());
                if !dtmf || sequence.is_some() || !actual {
                    return Err(RuntimeError::Rejected);
                }
                return Ok(LinkEffect::VoiceMenu(exit, permit));
            }
            Action::PhoneDial(number) => {
                if !Action::permits_outgoing_phone(source) {
                    return Err(RuntimeError::Rejected);
                }
                return Ok(LinkEffect::PhoneDial(number, permit));
            }
            Action::PhoneHangup(target) => {
                if !Action::permits_outgoing_phone(source) {
                    return Err(RuntimeError::Rejected);
                }
                return Ok(LinkEffect::PhoneHangup(target, permit));
            }
            Action::ScopedLinks(action, link_type) => {
                let mut operation = DigitOperation::new(
                    Command {
                        action,
                        node: String::new(),
                    },
                    None,
                );
                operation.link_type = Some(link_type);
                operation
            }
            Action::Link(c) => {
                let target = if matches!(
                    c.action,
                    LinkAction::Monitor
                        | LinkAction::Transceive
                        | LinkAction::LocalMonitor
                        | LinkAction::PermanentMonitor
                        | LinkAction::PermanentTransceive
                        | LinkAction::PermanentLocalMonitor
                        | LinkAction::Disconnect
                        | LinkAction::DisconnectPermanent
                        | LinkAction::Command
                ) {
                    if let Some(commands) = commands {
                        commands
                            .node_operand(&c.node, dtmf)
                            .ok_or(RuntimeError::Rejected)?
                    } else {
                        c.node.to_string()
                    }
                } else {
                    c.node.to_string()
                };
                DigitOperation::new(
                    Command {
                        action: c.action,
                        node: target,
                    },
                    None,
                )
            }
            Action::Service(command) => {
                // Injected digits also decode as DTMF, but run inside a command sequence.
                if !dtmf || sequence.is_some() || !grant {
                    return Err(RuntimeError::Rejected);
                }
                permit.grant = Some(commands.ok_or(RuntimeError::Rejected)?.grant_deadline());
                return Ok(LinkEffect::Service(command, permit));
            }
            Action::Site(command) => {
                if !matches!(
                    source,
                    CommandSource::Scheduler | CommandSource::Management(_) | CommandSource::Host
                ) && !grant
                {
                    return Err(RuntimeError::Rejected);
                }
                if matches!(
                    source,
                    CommandSource::Receiver | CommandSource::Connection { .. }
                ) {
                    permit.grant = Some(
                        commands
                            .as_deref()
                            .ok_or(RuntimeError::Rejected)?
                            .grant_deadline(),
                    );
                }
                return Ok(LinkEffect::SiteCommand(command, permit));
            }
            Action::Host(
                action @ (crate::command_language::HostAction::PhoneGrammar(_)
                | crate::command_language::HostAction::PhoneAuthenticate(..)
                | crate::command_language::HostAction::PhoneRetire),
            ) => {
                let CommandSource::Connection { reply, .. } = source else {
                    return Err(RuntimeError::Rejected);
                };
                if reply.phone_source().is_none() {
                    return Err(RuntimeError::Rejected);
                }
                return Ok(LinkEffect::PrivatePhoneControl(
                    reply.clone(),
                    action,
                    permit,
                ));
            }
            Action::Host(crate::command_language::HostAction::LinkStatus) => {
                let effect = LinkEffect::Telemetry(
                    LinkAction::Status,
                    match source {
                        CommandSource::Connection { reply, .. } => Some(reply.clone()),
                        CommandSource::Receiver | CommandSource::Management(_) => None,
                        _ => return Err(RuntimeError::Unavailable),
                    },
                );
                return Ok(if operator {
                    effect.for_rf_operator()
                } else {
                    effect
                });
            }
            Action::Mute(crate::command_language::MuteTarget::Port) => {
                node.control
                    .telemetry
                    .rx_mute()
                    .fetch_add(1, Ordering::AcqRel);
                return Ok(LinkEffect::None);
            }
            Action::Mute(target) => {
                node.links
                    .toggle_ingress(&target, source)
                    .map_err(RuntimeError::Link)?;
                if matches!(target, crate::command_language::MuteTarget::PhonePatch(_))
                    && let Some(reply) = permit.reply.filter(|reply| reply.phone_source().is_some())
                {
                    use crate::messages::OperationResult;
                    let result = if reply.rx_muted() {
                        OperationResult::CallerMuted
                    } else {
                        OperationResult::CallerUnmuted
                    };
                    return Ok(LinkEffect::PrivatePhoneResult(reply, result));
                }
                return Ok(LinkEffect::None);
            }
            Action::SetTelemetryEnabled {
                kind,
                name,
                enabled,
            } => {
                return node
                    .control
                    .telemetry
                    .set_automatic_telemetry(kind, &name, enabled)
                    .then_some(LinkEffect::None)
                    .ok_or(RuntimeError::Rejected);
            }
            Action::Pause(_) | Action::ExecuteDtmf(_) => {
                return node
                    .enqueue_single(invocation, clock.now_ms)
                    .map(LinkEffect::CommandQueued);
            }
            Action::CallMacro(key) => {
                return node
                    .enqueue_program(
                        key,
                        invocation.context,
                        clock.now_ms,
                        permit.deadline,
                        operator,
                    )
                    .map(LinkEffect::CommandQueued);
            }
            Action::Message(name, destination) => {
                use crate::command_language::Destination as D;
                use crate::controller::PlaybackDestination as P;
                let audience = match destination {
                    D::Local => P::Local,
                    D::Peers => P::Peers,
                    D::LocalAndLinks => P::LocalAndLinks,
                };
                return node.queue_command_message(
                    &name,
                    Some(audience),
                    false,
                    permit.reply.filter(|reply| reply.phone_source().is_some()),
                    clock,
                    message_trigger,
                );
            }
            Action::Radio(RadioAction::Command(remote)) => {
                let mut operation = DigitOperation::new(
                    Command {
                        action: LinkAction::RemoteBase,
                        node: String::new(),
                    },
                    None,
                );
                operation.remote = Some(remote);
                operation
            }
            Action::Administration(unlock, code) => {
                return commands
                    .filter(|c| c.profile().is_some())
                    .ok_or(RuntimeError::Rejected)?
                    .apply_admin(unlock, code.as_ref().map(|s| s.as_str()), clock.now_ms)
                    .then_some(LinkEffect::None)
                    .ok_or(RuntimeError::Rejected);
            }
            Action::PadTest => {
                commands.ok_or(RuntimeError::Rejected)?.start_pad();
                return Ok(LinkEffect::None);
            }
            Action::ExitCommandMode => {
                commands.ok_or(RuntimeError::Rejected)?.select_remote("");
                return Ok(LinkEffect::None);
            }
            Action::SendCommandDigit(target, digit) => DigitOperation::new(
                Command {
                    action: LinkAction::Command,
                    node: target.to_string(),
                },
                Some(*digit),
            ),
            _ => return Err(RuntimeError::Unavailable),
        };
        if let CommandSource::Connection { origin, reply } = source {
            op.reply = Some(reply.clone());
            op.origin = Some(origin.clone());
        }
        op.admin_authorized = grant;
        op.action_permit = Some(permit);
        if op.command.action == LinkAction::Command && op.digit.is_none() {
            if !matches!(
                source,
                CommandSource::Receiver | CommandSource::Connection { .. }
            ) {
                return Err(RuntimeError::Unavailable);
            }
            return Ok(LinkEffect::VerifyCommandTarget(op));
        }
        let (peer, reply) = (op.command.node.clone(), op.reply.clone());
        let result = match self.command(local, op, clock, false) {
            Ok(effect) => effect,
            Err(RuntimeError::Link(
                reason @ (crate::link::AdmissionError::Loop
                | crate::link::AdmissionError::UnsupportedRoute),
            )) if dtmf => {
                let message = match reason {
                    crate::link::AdmissionError::Loop => Message::LoopRejected { node: &peer },
                    _ => Message::RemoteCommandUnsupported { node: &peer },
                };
                if let Some(reply) = &reply {
                    if reply.phone_source().is_some() {
                        return self.prepare_phone_link_rejection(
                            local,
                            &peer,
                            reply.clone(),
                            message,
                        );
                    }
                    self.echo_response_requested(local, reply, clock.now_ms);
                }
                self.queue_link_rejection_response(local, &peer, reply, message, operator)?;
                return Ok(if sequence.is_none() {
                    LinkEffect::SpecificReplyQueued
                } else {
                    LinkEffect::None
                });
            }
            Err(error) => return Err(error),
        };
        if let LinkEffect::Message { selector, reply } = result {
            let node = self.node(local).ok_or(RuntimeError::MissingNode)?;
            let name = node
                .command_messages
                .as_ref()
                .and_then(|source| source.selectors.get(&selector))
                .cloned()
                .ok_or(RuntimeError::Rejected)?;
            node.queue_command_message(&name, None, true, reply, clock, message_trigger)
        } else if operator {
            Ok(result.for_rf_operator())
        } else {
            Ok(result)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::Command, command_language::Destination, runtime::aggregate_tests::command_runtime,
        station_fixture::PORT,
    };
    use serde_json::json;

    #[test]
    fn dispatch_rejects_restricted_actions_without_their_required_source() {
        use crate::{
            command_language::{HostAction, ServiceAction},
            link::PeerSignals,
            site::SiteCommand,
        };

        let mut runtime = command_runtime(json!({}), &[]);
        let clock = RuntimeClock {
            now_ms: 1000,
            wall_seconds: 0,
            wall_subsecond_ms: 0,
            civil: None,
        };
        let generation = runtime.node(PORT).unwrap().command_work().unwrap();
        let owner = ResourceScope::Port(PORT.parse().unwrap());
        let wrong_owner = ResourceScope::Site(crate::station_fixture::SITE.parse().unwrap());
        assert!(matches!(
            runtime.dispatch_action(
                PORT,
                Invocation {
                    context: InvocationContext {
                        owner: wrong_owner,
                        generation: generation.clone(),
                        source: CommandSource::Receiver,
                        requires_grant: false,
                        authorization: None,
                    },
                    action: Action::PadTest,
                    parameter: None,
                    origin: ParameterOrigin::Dtmf,
                },
                clock,
                None,
            ),
            Err(RuntimeError::Rejected)
        ));
        let step = ProgramStep {
            deadline: None,
            ticket: None,
            rf_response: true,
        };
        let linked = CommandSource::Connection {
            origin: "1234".into(),
            reply: PeerSignals::new().reply_target(),
        };
        let voice = Action::VoiceMenu { exit: true };
        let service = Action::Service(ServiceAction::RestartController);
        let acknowledge = Action::Site(SiteCommand::AlarmAcknowledge("rack".into()));
        let retire = Action::Host(HostAction::PhoneRetire);
        for (action, source, origin, sequence) in [
            (
                voice.clone(),
                CommandSource::Receiver,
                ParameterOrigin::Typed,
                None,
            ),
            (
                voice.clone(),
                CommandSource::Receiver,
                ParameterOrigin::Dtmf,
                Some(step),
            ),
            (voice, linked.clone(), ParameterOrigin::Dtmf, None),
            (
                service,
                CommandSource::Receiver,
                ParameterOrigin::Typed,
                None,
            ),
            (
                acknowledge,
                CommandSource::Receiver,
                ParameterOrigin::Dtmf,
                None,
            ),
            (
                retire.clone(),
                CommandSource::Receiver,
                ParameterOrigin::Dtmf,
                None,
            ),
            (retire, linked, ParameterOrigin::Dtmf, None),
        ] {
            let invocation = Invocation {
                context: InvocationContext {
                    owner,
                    generation: generation.clone(),
                    source,
                    requires_grant: false,
                    authorization: None,
                },
                action,
                parameter: None,
                origin,
            };
            assert!(matches!(
                runtime.dispatch_action(PORT, invocation, clock, sequence),
                Err(RuntimeError::Rejected)
            ));
        }
        assert!(runtime.stop(clock.now_ms));
    }

    #[test]
    fn pending_command_uses_the_configured_reply_destination_for_rf_wait() {
        let mut runtime = command_runtime(
            json!({}),
            &[
                (
                    "message",
                    "local-notice",
                    json!({"dtmf_id":"1","content":"Local notice","playback":{"destination":"local"}}),
                ),
                (
                    "message",
                    "peer-notice",
                    json!({"dtmf_id":"2","content":"Peer notice","playback":{"destination":"peers"}}),
                ),
            ],
        );
        let station = runtime.node(PORT).unwrap();
        let receiver = CommandSource::Receiver;
        let link = |action, node: &str| {
            Action::Link(Command {
                action,
                node: node.into(),
            })
        };
        for (selector, heard_locally) in [("1", true), ("2", false), ("3", false)] {
            assert_eq!(
                station.action_expects_rf_reply(&link(LinkAction::Message, selector), &receiver),
                heard_locally
            );
        }
        assert!(station.action_expects_rf_reply(&link(LinkAction::SiteStatus, "3"), &receiver));
        assert!(station.action_expects_rf_reply(&link(LinkAction::Status, ""), &receiver));
        assert!(!station.action_expects_rf_reply(&link(LinkAction::ParrotEnable, ""), &receiver));
        let peer_message = Action::Message("Peer notice".into(), Destination::Peers);
        assert!(!station.action_expects_rf_reply(&peer_message, &receiver));
        let dial = Action::PhoneDial("5550123".into());
        assert!(station.action_expects_rf_reply(&dial, &receiver));
        assert!(
            !station.action_expects_rf_reply(&dial, &CommandSource::Management("operator".into()))
        );
        assert!(runtime.stop(0));
    }

    #[test]
    fn a_selected_message_cannot_reuse_a_retired_connection_reply() {
        let mut runtime = command_runtime(json!({}), &[]);
        let signals = crate::link::PeerSignals::new();
        let reply = signals.reply_target();
        signals.end();
        let clock = RuntimeClock {
            now_ms: 1000,
            wall_seconds: 0,
            wall_subsecond_ms: 0,
            civil: None,
        };
        let node = runtime.node(PORT).unwrap();
        assert!(
            node.command_messages
                .as_ref()
                .unwrap()
                .recipe("Link report")
                .is_ok()
        );
        assert!(matches!(
            node.queue_command_message(
                "Link report",
                None,
                true,
                Some(reply.clone()),
                clock,
                MessageTrigger::Connection(&reply),
            ),
            Err(RuntimeError::Rejected)
        ));
        assert!(runtime.stop(clock.now_ms));
    }
}

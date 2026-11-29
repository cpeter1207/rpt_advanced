//! Execute prepared actions on the same serialized owners used by the product host.
use super::*;
use crate::{
    command_language::{
        Action, CommandSource, Invocation, InvocationContext, ParameterOrigin, RadioAction,
    },
    config::resources::candidate::{ModularCandidate, ResourceId, ResourceScope},
    runtime::dtmf::{CommandProfile, MappedInput},
};

/// Renderer inputs already resolved by the owning generation.
pub struct CommandRenderers<'a> {
    /// Installed locale catalog used by the active station.
    pub catalog: MessageCatalog,
    /// Effective language of this port.
    pub language: &'a unic_langid::LanguageIdentifier,
    /// Effective public speech renderer defaults.
    pub speech: &'a crate::config::ResolvedSpeechSettings,
    /// Effective public Morse renderer defaults.
    pub morse: &'a crate::config::ResolvedMorseSettings,
}
pub(super) struct CommandMessages {
    messages: Arc<crate::config::resources::profiles::public_messages::ScopedMessages>,
    fixed: Arc<std::collections::BTreeMap<String, crate::composition::Composition>>,
    pub(super) port: super::super::MessagePortIdentity,
    selectors: std::collections::BTreeMap<String, String>,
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
        match self.links.command_profile() {
            Some(p) => p.network_node.as_deref(),
            None => self
                .name
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then_some(&self.name),
        }
    }
    /// Bind the registry's command language to an already-running port. Legacy network names
    /// identify a running slot only when its explicit AllStarLink account actually matches.
    pub fn install_command_profile(
        &mut self,
        candidate: &ModularCandidate<'_>,
        port: ResourceId,
        zone: Option<&str>,
        clock: RuntimeClock,
        renderers: CommandRenderers<'_>,
    ) -> Result<(), RuntimeError> {
        let profiles = candidate
            .resolve_protocol_profiles()
            .map_err(|_| RuntimeError::Preparation)?;
        let registered = profiles.port(port).ok_or(RuntimeError::MissingNode)?;
        let account = registered
            .allstarlink
            .as_ref()
            .and_then(|p| p.settings.node_number);
        // Numeric and UUID runtime slots have exact registry owners. Public labels are
        // only eligible when they do not name a different account or port.
        let numeric_slot = self
            .name
            .parse::<std::num::NonZeroU64>()
            .ok()
            .filter(|_| self.name.bytes().all(|b| b.is_ascii_digit()));
        let other_owner = profiles.ports().any(|(id, p)| {
            id != port
                && (self.name == id.to_string()
                    || p.allstarlink
                        .as_ref()
                        .and_then(|a| a.settings.node_number)
                        .is_some_and(|n| Some(n) == numeric_slot))
        });
        if !registered.metadata.enabled
            || other_owner
            || !(self.name == port.to_string()
                || account.is_some() && numeric_slot == account
                || self.name == registered.key.as_str())
        {
            return Err(RuntimeError::MissingNode);
        }
        let scope = ResourceScope::Port(port);
        if self.programs.owner.is_some_and(|owner| owner != scope) {
            return Err(RuntimeError::Rejected);
        }
        let settings = candidate
            .command_language(scope)
            .map_err(|_| RuntimeError::Preparation)?;
        let messages = candidate
            .message_profiles(
                scope,
                renderers.catalog,
                renderers.language,
                renderers.speech,
                renderers.morse,
            )
            .map_err(|_| RuntimeError::Preparation)?;
        let fixed = messages
            .command_messages(&settings)
            .map_err(|_| RuntimeError::Preparation)?;
        let events = candidate
            .event_profiles(&settings, zone)
            .map_err(|_| RuntimeError::Preparation)?;
        let prepared = PreparedCommands::new(
            registered,
            &settings,
            Arc::new(messages),
            Arc::new(fixed),
            &events,
            Some(self),
            self.control.generation,
            self.links.schedule().map(LinkScheduler::generation),
        )?;
        let activity = self.event_activity();
        prepared.install(self, clock, activity);
        Ok(())
    }
}

enum MessageTrigger<'a> {
    None,
    Scheduled(&'a super::super::scheduler::EventTicket),
    Connection(&'a crate::link::PeerReply),
}

impl<A: Send, C: Send> RuntimeNode<A, C> {
    fn queue_command_message(
        &mut self,
        text: &str,
        audience: Option<crate::controller::PlaybackDestination>,
        configured_audience: bool,
        reply: Option<crate::link::PeerReply>,
        clock: RuntimeClock,
        trigger: MessageTrigger<'_>,
    ) -> Result<LinkEffect, RuntimeError> {
        use crate::{composition::MorseRequirement, controller::PreparedMedia};
        let source = self
            .command_messages
            .as_ref()
            .ok_or(RuntimeError::Unavailable)?;
        let compiled;
        let recipe = if let Some(fixed) = source.fixed.get(text) {
            fixed
        } else if let Some(named) = source.messages.recipes.get(text) {
            named
        } else {
            compiled = source
                .messages
                .compile_inline(text, MorseRequirement::Optional)
                .map_err(|_| RuntimeError::Rejected)?;
            &compiled
        };
        if reply.as_ref().is_some_and(crate::link::PeerReply::ended) {
            return Err(RuntimeError::Rejected);
        }
        let settings = recipe.settings_for(None);
        let audience = audience.unwrap_or(settings.playback.destination);
        let phone = reply.as_ref().is_some_and(|r| r.phone_source().is_some());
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
        self.control.telemetry.reclaim().for_each(drop);
        if !phone && !self.control.telemetry.can_queue_status() {
            return Err(RuntimeError::Busy);
        }
        let mut values = self.message_values(clock, &source.messages.catalog)?;
        match trigger {
            MessageTrigger::None => {}
            MessageTrigger::Scheduled(ticket) => {
                capture_event_message(ticket, &source.messages.catalog, &mut values)?;
            }
            MessageTrigger::Connection(reply) => values.event = self.command_message_event(reply),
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
        let deadline = self
            .control
            .activity
            .current_sample()
            .saturating_add(settings.delivery.maximum_wait_ms.saturating_mul(48));
        let prepared = PreparedMedia::new_stream(stream)
            .map_err(|_| RuntimeError::Preparation)?
            .with_playback_policy(policy)
            .with_delivery(deadline, settings.delivery);
        let prepared = if configured_audience {
            prepared.wait_for_unkey(reply)
        } else {
            prepared.reply_to(reply)
        };
        self.control
            .telemetry
            .queue_prepared_status(prepared)
            .then_some(LinkEffect::None)
            .ok_or(RuntimeError::Busy)
    }
}

fn capture_event_message(
    ticket: &super::super::scheduler::EventTicket,
    catalog: &MessageCatalog,
    values: &mut super::super::MessageValueSnapshot,
) -> Result<(), RuntimeError> {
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
        return Ok(());
    };
    let seconds = boundary
        .due
        .saturating_sub(ticket.observed.wall_seconds)
        .max(0) as u64;
    let Some((civil, _)) = ticket.observed.civil else {
        return Ok(());
    };
    let duration = catalog
        .format_duration(seconds, civil)
        .map_err(|_| RuntimeError::Preparation)?;
    values.time_remaining = Some(MessageArgument::Forms(duration.clone()));
    let Some((target, connecting)) = &boundary.route else {
        return Ok(());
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
    Ok(())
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
                }
            }
            Some(_) => return Err(RuntimeError::Rejected),
            None => InvocationContext {
                owner,
                generation: active,
                source: CommandSource::Host,
                requires_grant: false,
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
            permit
                .and_then(|p| p.deadline)
                .map(|deadline| (deadline, None)),
        )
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
        };
        let commands = node
            .links
            .command_source(&context.source)
            .ok_or(RuntimeError::Rejected)?;
        let invocation = input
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
            .map_err(|_| RuntimeError::Rejected)?;
        let specific = match &invocation.action {
            Action::PadTest | Action::Message(..) => true,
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
        sequence: Option<(u64, Option<&super::super::scheduler::EventTicket>)>,
    ) -> Result<LinkEffect, RuntimeError> {
        let node = self.node(local).ok_or(RuntimeError::MissingNode)?;
        if node
            .links
            .command_profile()
            .is_none_or(|p| p.owner != invocation.context.owner)
            || node
                .command_work()
                .is_none_or(|work| !work.same_owner(&invocation.context.generation))
            || !invocation.context.generation.is_current()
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
        let mut permit = super::super::dtmf::ActionPermit {
            source: source.clone(),
            receiver: matches!(source, CommandSource::Receiver),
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
            deadline: sequence.map(|(deadline, _)| deadline),
        };
        let message_trigger = match (sequence.and_then(|(_, ticket)| ticket), source) {
            (Some(ticket), _) => MessageTrigger::Scheduled(ticket),
            (None, CommandSource::Connection { reply, .. }) => MessageTrigger::Connection(reply),
            (None, _) => MessageTrigger::None,
        };
        let dtmf = invocation.origin == ParameterOrigin::Dtmf;
        let mut op = match invocation.action {
            Action::PhoneDial(number) => {
                if !Action::permits_outgoing_phone(source) {
                    return Err(RuntimeError::Rejected);
                }
                return Ok(LinkEffect::PhoneDial(number, permit));
            }
            Action::PhoneHangup => {
                if !Action::permits_outgoing_phone(source) {
                    return Err(RuntimeError::Rejected);
                }
                return Ok(LinkEffect::PhoneHangup(permit));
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
                return Ok(LinkEffect::Telemetry(
                    LinkAction::Status,
                    match source {
                        CommandSource::Connection { reply, .. } => Some(reply.clone()),
                        CommandSource::Receiver | CommandSource::Management(_) => None,
                        _ => return Err(RuntimeError::Unavailable),
                    },
                ));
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
            Action::Pause(_) | Action::ExecuteDtmf(_) => {
                return node
                    .enqueue_single(invocation, clock.now_ms)
                    .map(LinkEffect::CommandQueued);
            }
            Action::CallMacro(key) => {
                return node
                    .enqueue_program(key, invocation.context, clock.now_ms, permit.deadline)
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
                self.queue_link_rejection(local, &peer, reply, message)?;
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
        } else {
            Ok(result)
        }
    }
}

//! Cooperative macro frames and action admission on the serialized runtime owner.
use super::*;
use crate::command_language::{
    Action, CommandSource, Invocation, InvocationContext, MacroBudget, MacroOutcome,
    ProtectedOperand,
};
use crate::runtime::{
    dtmf::{CommandProfile, MappedCollector},
    scheduler::{BeginDecision, EventTicket, MacroAdmission},
};
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU8},
    },
};

const QUEUE_CAPACITY: usize = 64;
/// Visit non-call actions in execution order within one macro lookahead's action and depth limits.
pub(super) fn macro_actions<'a>(
    language: &'a crate::command_language::CommandLanguage,
    actions: &'a [crate::command_language::PreparedAction],
) -> impl Iterator<Item = &'a Action> {
    let mut stack = vec![actions.iter()];
    let mut remaining = language.limits.max_actions;
    std::iter::from_fn(move || {
        loop {
            let Some(entry) = stack.last_mut()?.next() else {
                stack.pop();
                continue;
            };
            remaining = remaining.checked_sub(1)?;
            if let Action::CallMacro(key) = &entry.action {
                if stack.len() < language.limits.max_depth
                    && let Some(nested) = language.macros.get(key)
                {
                    stack.push(nested.iter());
                }
            } else {
                return Some(&entry.action);
            }
        }
    })
}

struct Input {
    symbols: ProtectedOperand<String>,
    next: usize,
    collector: MappedCollector,
    context: InvocationContext,
}
enum Frame {
    Actions { key: String, next: usize },
    Single(Option<Invocation>),
    Digits(Input),
}
struct Program {
    terminal: CommandResponse,
    _collector: Option<Arc<()>>,
    budget: MacroBudget,
    frames: Vec<Frame>,
    due: u64,
    wait_context: Option<InvocationContext>,
    deadline: u64,
    receipt: Option<Arc<AtomicU8>>,
    ticket: Option<EventTicket>,
    begun: bool,
    rf_response: bool,
    operator_wait: Option<crate::controller::CommandWait>,
}
enum Progress {
    Wait,
    Effect(Invocation),
    Done(MacroOutcome),
}
impl Program {
    fn new(
        profile: &Arc<CommandProfile>,
        frame: Frame,
        context: InvocationContext,
        now: u64,
        ticket: Option<EventTicket>,
    ) -> Self {
        Self {
            _collector: None,
            terminal: CommandResponse::default(),
            budget: MacroBudget::start(profile.language.clone(), context, now),
            frames: vec![frame],
            due: now,
            wait_context: None,
            deadline: now.saturating_add(profile.language.limits.max_duration_ms),
            receipt: None,
            begun: false,
            rf_response: false,
            operator_wait: None,
            ticket,
        }
    }
    fn set_rf_wait(&mut self, control: &crate::controller::ControllerControl, expected: bool) {
        if expected {
            self.operator_wait
                .get_or_insert_with(|| control.begin_operator_work());
        } else {
            self.operator_wait = None;
        }
    }
    fn remaining_rf_reply<A: Send, C: Send>(&self, node: &RuntimeNode<A, C>) -> bool {
        let language = self.budget.language();
        let source = &self.budget.context().source;
        self.frames.iter().rev().any(|frame| match frame {
            Frame::Actions { key, next } => {
                node.macro_expects_rf_reply(language, key, *next, source)
            }
            // Lookahead runs after the single invocation has been taken.
            Frame::Single(_) | Frame::Digits(_) => false,
        })
    }

    fn advance(
        &mut self,
        profile: &Arc<CommandProfile>,
        grant: bool,
        radio: bool,
        now: u64,
    ) -> Result<Progress, MacroOutcome> {
        self.budget.resume(grant, now)?;
        if let Some(context) = &self.wait_context {
            context
                .recheck(grant)
                .map_err(|_| MacroOutcome::Cancelled)?;
        }
        if let Some(receipt) = &self.receipt {
            match receipt.load(Ordering::Acquire) {
                0 => return Ok(Progress::Wait),
                1 => self.receipt = None,
                _ => return Err(MacroOutcome::Rejected),
            }
        }
        if now < self.due {
            return Ok(Progress::Wait);
        }
        self.wait_context = None;
        loop {
            let invocation = match self.frames.last_mut().ok_or(MacroOutcome::Rejected)? {
                Frame::Single(action) => match action.take() {
                    Some(invocation) => invocation,
                    None => return Ok(Progress::Done(MacroOutcome::Completed)),
                },
                Frame::Actions { key, next } => {
                    let actions = self
                        .budget
                        .language()
                        .macros
                        .get(key)
                        .ok_or(MacroOutcome::Rejected)?;
                    let Some(p) = actions.get(*next) else {
                        self.frames.pop();
                        if let Some(done) = self.budget.finish_frame() {
                            return Ok(Progress::Done(done));
                        }
                        continue;
                    };
                    *next += 1;
                    p.admit(self.budget.context(), grant)
                        .map_err(|_| MacroOutcome::Rejected)?
                }
                Frame::Digits(input) => {
                    input
                        .context
                        .recheck(grant)
                        .map_err(|_| MacroOutcome::Cancelled)?;
                    let event = match input.symbols.as_bytes().get(input.next) {
                        Some(&c) => {
                            input.next += 1;
                            DigitEvent::Digit {
                                digit: char::from(c),
                                now_ms: now,
                            }
                        }
                        None if input.collector.active() => DigitEvent::Digit {
                            digit: '\0',
                            now_ms: now,
                        },
                        None => {
                            self.frames.pop();
                            continue;
                        }
                    };
                    let tail = matches!(event, DigitEvent::Digit { digit: '\0', .. });
                    let Some(DigitOutcome::Mapped(input_result)) =
                        input.collector.feed(event, true)
                    else {
                        if tail && input.collector.active() {
                            return Ok(Progress::Wait);
                        }
                        continue;
                    };
                    let mapped = profile
                        .language
                        .match_completed(&input_result.symbols)
                        .ok_or(MacroOutcome::Rejected)?;
                    self.terminal.0.mapped.store(true, Ordering::Release);
                    mapped
                        .admit(&input.context, grant, radio, true)
                        .map_err(|_| MacroOutcome::Rejected)?
                }
            };
            self.budget.charge(&invocation.action)?;
            match invocation.action {
                Action::Pause(duration) => {
                    self.wait_context = Some(invocation.context);
                    self.due =
                        now.saturating_add(duration.unwrap_or(profile.language.limits.pause_ms));
                    return Ok(Progress::Wait);
                }
                Action::CallMacro(key) => {
                    self.budget.enter_child(invocation.context.requires_grant)?;
                    self.frames.push(Frame::Actions { key, next: 0 });
                }
                Action::ExecuteDtmf(symbols) => {
                    self.frames.push(Frame::Digits(Input {
                        symbols,
                        next: 0,
                        collector: MappedCollector::new(
                            profile.clone(),
                            invocation.context.generation.id(),
                        ),
                        context: invocation.context,
                    }));
                }
                _ => {
                    self.wait_context = Some(invocation.context.clone());
                    return Ok(Progress::Effect(invocation));
                }
            }
        }
    }
}

/// Completion of an external action's normal admission. Dropped responses reject the waiting sequence.
pub struct CommandReceipt(Arc<AtomicU8>);
impl CommandReceipt {
    /// A normal asynchronous connect is admitted when its bounded dial work is accepted.
    pub fn settle(self, accepted: bool) {
        self.0
            .store(if accepted { 1 } else { 2 }, Ordering::Release);
    }
}
impl Drop for CommandReceipt {
    fn drop(&mut self) {
        let _ = self
            .0
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire);
    }
}

/// A pollable terminal result retained by the owner of one admitted invocation.
#[derive(Clone, Default)]
pub struct CommandResponse(Arc<ResponseState>);

#[derive(Default)]
struct ResponseState {
    outcome: AtomicU8,
    mapped: AtomicBool,
    text: Mutex<Option<String>>,
}
impl CommandResponse {
    /// None while pending; a terminal result remains readable after subsequent invocations.
    pub fn outcome(&self) -> Option<MacroOutcome> {
        match self.0.outcome.load(Ordering::Acquire) {
            1 => Some(MacroOutcome::Completed),
            2 => Some(MacroOutcome::Rejected),
            3 => Some(MacroOutcome::Cancelled),
            4 => Some(MacroOutcome::Limit),
            _ => None,
        }
    }
    fn finish(&self, outcome: MacroOutcome) {
        let value = match outcome {
            MacroOutcome::Completed => 1,
            MacroOutcome::Rejected => 2,
            MacroOutcome::Cancelled => 3,
            MacroOutcome::Limit => 4,
        };
        let _ = self
            .0
            .outcome
            .compare_exchange(0, value, Ordering::AcqRel, Ordering::Acquire);
    }
}
impl<A: Send, C: Send> Runtime<A, C> {
    /// Localize the terminal reply of one mapped management DTMF submission.
    pub fn command_feedback(&mut self, local: &str, response: &CommandResponse) -> Option<String> {
        use crate::messages::{Message, OperationResult};
        if !response.0.mapped.load(Ordering::Acquire) {
            return None;
        }
        let result = match response.outcome()? {
            MacroOutcome::Completed => {
                if let Some(text) = response.0.text.lock().expect("command feedback").clone() {
                    return Some(text);
                }
                OperationResult::Completed
            }
            MacroOutcome::Rejected => OperationResult::Unavailable,
            MacroOutcome::Cancelled | MacroOutcome::Limit => OperationResult::Failed,
        };
        self.node(local)?
            .control
            .catalog
            .format(&Message::OperationResult { result })
            .ok()
            .map(|forms| forms.text)
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.terminal.finish(MacroOutcome::Cancelled);
    }
}
/// Result observed on the running port after complete execution, including children and waits.
pub struct CommandCompletion {
    /// Original source for private command feedback.
    pub source: CommandSource,
    /// Terminal status of the root invocation.
    pub outcome: MacroOutcome,
}
#[derive(Default)]
pub(super) struct CommandPrograms {
    pub(super) generation: Option<super::super::generation::ScopedGeneration>,
    queue: VecDeque<Program>,
    pub(super) scheduler: Option<EventScheduler>,
    pub(super) owner: Option<crate::config::resources::candidate::ResourceScope>,
    activation_pending: bool,
    completed: Option<CommandCompletion>,
}
impl CommandPrograms {
    fn push(
        &mut self,
        profile: &Arc<CommandProfile>,
        frame: Frame,
        ctx: InvocationContext,
        now: u64,
        ticket: Option<EventTicket>,
        collector: Option<Arc<()>>,
    ) -> Result<CommandResponse, RuntimeError> {
        if self.queue.len() >= QUEUE_CAPACITY {
            return Err(RuntimeError::Busy);
        }
        if matches!(&frame,Frame::Actions{key,..} if !profile.language.macros.contains_key(key)) {
            return Err(RuntimeError::Rejected);
        }
        let mut p = Program::new(profile, frame, ctx, now, ticket);
        p._collector = collector;
        let response = p.terminal.clone();
        self.queue.push_back(p);
        Ok(response)
    }
    pub(super) fn activate_scheduler(&mut self, mut next: EventScheduler, pending: bool) {
        // A replaced generation cannot execute any old continuation. Release retained
        // reservations using the scheduler's matching token before installing it.
        while let Some(program) = self.queue.pop_front() {
            if let Some(ticket) = program
                .ticket
                .as_ref()
                .and_then(|ticket| next.rebind(ticket))
            {
                next.terminate(&ticket, MacroOutcome::Cancelled);
            }
            self.finish(program, MacroOutcome::Cancelled);
        }
        self.scheduler = Some(next);
        self.activation_pending = pending;
    }
    fn finish(&mut self, p: Program, outcome: MacroOutcome) {
        p.terminal.finish(outcome);
        if let Some((ticket, scheduler)) = p.ticket.as_ref().zip(self.scheduler.as_mut()) {
            scheduler.terminate(ticket, outcome);
        }
        self.completed = Some(CommandCompletion {
            source: p.budget.context().source.clone(),
            outcome,
        });
    }
}
impl<A: Send, C: Send> RuntimeNode<A, C> {
    fn macro_expects_rf_reply(
        &self,
        language: &crate::command_language::CommandLanguage,
        key: &str,
        next: usize,
        source: &CommandSource,
    ) -> bool {
        let remaining = language
            .macros
            .get(key)
            .and_then(|actions| actions.get(next..))
            .unwrap_or_default();
        macro_actions(language, remaining)
            .any(|action| self.action_expects_rf_reply(action, source))
    }

    pub(super) fn enqueue_program(
        &mut self,
        key: String,
        ctx: InvocationContext,
        now: u64,
        deadline: Option<u64>,
        rf_response: bool,
    ) -> Result<CommandResponse, RuntimeError> {
        let pin = self
            .links
            .command_source(&ctx.source)
            .and_then(|c| c.collector_pin());
        let p = self.links.command_profile().ok_or(RuntimeError::Rejected)?;
        let expected =
            rf_response && self.macro_expects_rf_reply(&p.language, &key, 0, &ctx.source);
        let receipt =
            self.programs
                .push(p, Frame::Actions { key, next: 0 }, ctx, now, None, pin)?;
        let child = self.programs.queue.back_mut().expect("just enqueued");
        child.rf_response = rf_response;
        child.set_rf_wait(&self.control.telemetry, expected);
        if let Some(deadline) = deadline {
            child.deadline = child.deadline.min(deadline);
        }
        Ok(receipt)
    }
    pub(super) fn enqueue_single(
        &mut self,
        action: Invocation,
        now: u64,
    ) -> Result<CommandResponse, RuntimeError> {
        let context = action.context.clone();
        let pin = self
            .links
            .command_source(&context.source)
            .and_then(|c| c.collector_pin());
        let profile = self.links.command_profile().ok_or(RuntimeError::Rejected)?;
        let rf_response = matches!(action.action, Action::ExecuteDtmf(_))
            && matches!(
                context.source,
                CommandSource::Receiver | CommandSource::Management(_)
            );
        let response = self.programs.push(
            profile,
            Frame::Single(Some(action)),
            context,
            now,
            None,
            pin,
        )?;
        self.programs
            .queue
            .back_mut()
            .expect("just enqueued")
            .rf_response = rf_response;
        Ok(response)
    }
    fn offer_program(&mut self, clock: RuntimeClock) -> Result<(), RuntimeError> {
        let activity = self.event_activity();
        let Some(profile) = self.links.command_profile().cloned() else {
            return Ok(());
        };
        let Some(s) = self.programs.scheduler.as_mut() else {
            return Ok(());
        };
        let observation = if self.programs.activation_pending {
            s.activate(clock, activity)
        } else {
            s.observe(clock, activity)
        };
        if observation.is_err() {
            return Ok(());
        }
        self.programs.activation_pending = false;
        self.links.apply_event_groups(&self.name, s);
        let Some(ticket) = s.offer() else {
            return Ok(());
        };
        let ctx = InvocationContext {
            owner: profile.owner,
            source: CommandSource::Scheduler,
            generation: self.command_work().ok_or(RuntimeError::Rejected)?,
            requires_grant: false,
            authorization: None,
        };
        let result = self.programs.push(
            &profile,
            Frame::Actions {
                key: ticket.command.key.clone(),
                next: 0,
            },
            ctx,
            clock.now_ms,
            Some(ticket.clone()),
            None,
        );
        self.programs
            .scheduler
            .as_mut()
            .expect("offering scheduler")
            .admission(
                &ticket,
                match result {
                    Ok(_) => MacroAdmission::Queued,
                    Err(RuntimeError::Busy) => MacroAdmission::Busy,
                    _ => MacroAdmission::Rejected,
                },
            );
        Ok(())
    }
    /// Take the terminal result from the serialized command pump.
    pub fn take_command_completion(&mut self) -> Option<CommandCompletion> {
        self.programs.completed.take()
    }
}
impl<A: Send, C: Send> Runtime<A, C> {
    /// Advance the current invocation and offer its next domain effect for actual host admission.
    /// The next step awaits the returned receipt, preserving ordering across pauses and backpressure.
    pub fn advance_commands(
        &mut self,
        local: &str,
        clock: RuntimeClock,
    ) -> Result<Option<(LinkEffect, CommandReceipt)>, RuntimeError> {
        let node = self.node(local).ok_or(RuntimeError::MissingNode)?;
        node.offer_program(clock)?;
        let Some(mut p) = node.programs.queue.pop_front() else {
            return Ok(None);
        };
        let profile = node.links.command_profile().cloned();
        let radio = node.links.radio_commands_enabled();
        let grant = node
            .links
            .command_source(&p.budget.context().source)
            .is_some_and(|c| c.admin_unlocked(clock.now_ms));
        let Some(profile) = profile else {
            node.programs.finish(p, MacroOutcome::Cancelled);
            return Ok(None);
        };
        if clock.now_ms > p.deadline {
            node.programs.finish(p, MacroOutcome::Limit);
            return Ok(None);
        }
        if let Err(outcome) = p.budget.resume(grant, clock.now_ms) {
            node.programs.finish(p, outcome);
            return Ok(None);
        }
        if let Some(ticket) = &p.ticket
            && !p.begun
        {
            let activity = node.event_activity();
            match node.programs.scheduler.as_mut().and_then(|s| {
                let decision = s.begin_at(ticket, clock, activity).ok()?;
                node.links.apply_event_groups(&node.name, s);
                Some(decision)
            }) {
                Some(BeginDecision::Begin) => p.begun = true,
                Some(BeginDecision::Retired) => {
                    node.programs.finish(p, MacroOutcome::Cancelled);
                    return Ok(None);
                }
                _ => {
                    node.programs.queue.push_front(p);
                    return Ok(None);
                }
            }
        }
        let prior_due = p.due;
        let was_admitting = p.receipt.is_some();
        let progress = p.advance(&profile, grant, radio, clock.now_ms);
        match progress {
            Ok(Progress::Effect(invocation)) => {
                let expected = p.rf_response
                    && (node
                        .action_expects_rf_reply(&invocation.action, &invocation.context.source)
                        || p.remaining_rf_reply(node));
                p.set_rf_wait(&node.control.telemetry, expected);
                match self.dispatch_action(
                    local,
                    invocation,
                    clock,
                    Some(super::command_dispatch::ProgramStep {
                        deadline: Some(p.deadline),
                        ticket: p.ticket.as_ref(),
                        rf_response: p.rf_response,
                    }),
                ) {
                    Ok(effect) => {
                        let node = self.node(local).expect("same serialized port");
                        let response = match &effect {
                            LinkEffect::OperatorResponse(response) => response.as_ref(),
                            effect => effect,
                        };
                        if p.terminal.0.mapped.load(Ordering::Acquire)
                            && matches!(&p.budget.context().source, CommandSource::Management(_))
                            && matches!(
                                response,
                                LinkEffect::Telemetry(
                                    crate::command::LinkAction::Status
                                        | crate::command::LinkAction::FullStatus,
                                    None
                                )
                            )
                            && let Ok((forms, _)) = super::render::direct_status(
                                node.links.manager(),
                                &node.control.catalog,
                            )
                        {
                            *p.terminal.0.text.lock().expect("command feedback") = Some(forms.text);
                        }
                        let receipt = Arc::new(AtomicU8::new(0));
                        p.receipt = Some(receipt.clone());
                        node.programs.queue.push_front(p);
                        Ok(Some((effect, CommandReceipt(receipt))))
                    }
                    Err(_) => {
                        self.node(local)
                            .expect("same serialized port")
                            .programs
                            .finish(p, MacroOutcome::Rejected);
                        Ok(None)
                    }
                }
            }
            Ok(Progress::Wait) => {
                if p.rf_response && p.receipt.is_none() && (p.due != prior_due || was_admitting) {
                    let expected = p.remaining_rf_reply(node);
                    p.set_rf_wait(&node.control.telemetry, expected);
                }
                node.programs.queue.push_front(p);
                Ok(None)
            }
            Ok(Progress::Done(outcome)) | Err(outcome) => {
                node.programs.finish(p, outcome);
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command_language::prepare_runtime_action, runtime::aggregate_tests::command_runtime,
        station_fixture::PORT,
    };
    use serde_json::json;

    fn startup_runtime() -> Runtime<()> {
        command_runtime(
            json!({}),
            &[
                (
                    "macro",
                    "connect",
                    json!({"actions":[{"action":"connect","parameter":"00200"}]}),
                ),
                (
                    "event",
                    "boot",
                    json!({"start":{"at":"controller_start","macro":"connect"}}),
                ),
            ],
        )
    }

    fn clock() -> RuntimeClock {
        RuntimeClock {
            now_ms: 1000,
            wall_seconds: 100,
            wall_subsecond_ms: 0,
            civil: None,
        }
    }

    fn finish_startup(runtime: &mut Runtime<()>) {
        let Some((LinkEffect::Connect(attempt), receipt)) =
            runtime.advance_commands(PORT, clock()).unwrap()
        else {
            panic!("startup dial");
        };
        assert_eq!(attempt.remote(), "00200");
        runtime.node(PORT).unwrap().links().cancel_connect(attempt);
        receipt.settle(true);
        assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
        let node = runtime.node(PORT).unwrap();
        let completion = node.take_command_completion().unwrap();
        assert!(matches!(completion.source, CommandSource::Scheduler));
        assert_eq!(completion.outcome, MacroOutcome::Completed);
        assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
        assert!(
            runtime
                .node(PORT)
                .unwrap()
                .take_command_completion()
                .is_none()
        );
    }

    #[test]
    fn full_command_queue_retries_startup_after_older_requests_finish() {
        let mut runtime = startup_runtime();
        let port = PORT.parse().unwrap();
        let unknown =
            prepare_runtime_action(&json!({"action":"call_macro","macro":"unknown"})).unwrap();
        assert!(matches!(
            runtime.management_action(port, "operator", &unknown, clock()),
            Err(RuntimeError::Rejected)
        ));

        let unmatched =
            prepare_runtime_action(&json!({"action":"execute_dtmf","digits":"123#"})).unwrap();
        let mut pending = Vec::new();
        for _ in 0..QUEUE_CAPACITY {
            let (_, LinkEffect::CommandQueued(response)) = runtime
                .management_action(port, "operator", &unmatched, clock())
                .unwrap()
            else {
                panic!("queued management input");
            };
            pending.push(response);
        }
        assert!(matches!(
            runtime.management_action(port, "operator", &unmatched, clock()),
            Err(RuntimeError::Busy)
        ));
        for response in pending {
            assert_eq!(response.outcome(), None);
            assert!(runtime.advance_commands(PORT, clock()).unwrap().is_none());
            assert_eq!(response.outcome(), Some(MacroOutcome::Completed));
        }
        finish_startup(&mut runtime);
        assert!(runtime.stop(clock().now_ms));
    }

    #[test]
    fn queued_recovered_start_waits_for_the_wall_clock_to_return_to_its_window() {
        let dial = |node| json!({"actions":[{"action":"connect","parameter":node}]});
        let mut runtime = command_runtime(
            json!({}),
            &[
                ("macro", "manual", dial("00210")),
                ("macro", "start", dial("00220")),
                ("macro", "end", dial("00230")),
                (
                    "event",
                    "window",
                    json!({
                        "restart_recovery":true,
                        "start":{"at":"every day at 0:01 in UTC","macro":"start"},
                        "end":{"at":"every day at 0:05 in UTC","macro":"end"}
                    }),
                ),
            ],
        );
        let at = |wall_seconds, now_ms| RuntimeClock {
            wall_seconds,
            now_ms,
            ..clock()
        };
        let start = at(100, 1_000);
        let request =
            prepare_runtime_action(&json!({"action":"call_macro","macro":"manual"})).unwrap();
        let (_, LinkEffect::CommandQueued(manual)) = runtime
            .management_action(PORT.parse().unwrap(), "operator", &request, start)
            .unwrap()
        else {
            panic!("queued manual macro");
        };
        let Some((LinkEffect::Connect(blocker), receipt)) =
            runtime.advance_commands(PORT, start).unwrap()
        else {
            panic!("manual action ahead of the admitted recovery");
        };
        assert_eq!(blocker.remote(), "00210");
        assert_eq!(runtime.node(PORT).unwrap().programs.queue.len(), 2);
        runtime.node(PORT).unwrap().links().cancel_connect(blocker);
        receipt.settle(true);

        // Only wall time moves backwards. The queued restart recovery stays pending.
        let before_window = at(30, 2_000);
        assert!(
            runtime
                .advance_commands(PORT, before_window)
                .unwrap()
                .is_none()
        );
        assert_eq!(manual.outcome(), Some(MacroOutcome::Completed));
        let node = runtime.node(PORT).unwrap();
        assert!(matches!(
            node.take_command_completion().unwrap().source,
            CommandSource::Management(_)
        ));
        assert!(
            runtime
                .advance_commands(PORT, at(31, 3_000))
                .unwrap()
                .is_none()
        );
        let node = runtime.node(PORT).unwrap();
        assert!(node.take_command_completion().is_none());
        assert_eq!(node.programs.queue.len(), 1);

        for (when, target) in [(at(90, 4_000), "00220"), (at(300, 214_000), "00230")] {
            let Some((LinkEffect::Connect(attempt), receipt)) =
                runtime.advance_commands(PORT, when).unwrap()
            else {
                panic!("expected the configured boundary action {target}");
            };
            assert_eq!(attempt.remote(), target);
            runtime.node(PORT).unwrap().links().cancel_connect(attempt);
            receipt.settle(true);
            assert!(runtime.advance_commands(PORT, when).unwrap().is_none());
            let completion = runtime
                .node(PORT)
                .unwrap()
                .take_command_completion()
                .unwrap();
            assert!(matches!(completion.source, CommandSource::Scheduler));
            assert_eq!(completion.outcome, MacroOutcome::Completed);
            assert!(runtime.advance_commands(PORT, when).unwrap().is_none());
        }
        assert!(runtime.stop(214_000));
    }

    #[test]
    fn operator_activity_cue_respects_nested_macro_action_and_depth_limits() {
        use crate::{command::LinkAction, runtime::dtmf::DigitOutcome};

        for (actions, depth, admitted) in [(1, 2, false), (2, 1, false), (2, 2, true)] {
            let mut runtime = command_runtime(
                json!({
                    "mappings":{"report":{"command":"A","action":"call_macro","macro":"outer","protected":false}},
                    "macro_limits":{"max_actions":actions,"max_depth":depth}
                }),
                &[
                    (
                        "macro",
                        "outer",
                        json!({"actions":[{"action":"call_macro","macro":"status"}]}),
                    ),
                    (
                        "macro",
                        "status",
                        json!({"actions":[{"action":"link_status"}]}),
                    ),
                ],
            );
            let start = clock();
            assert!(
                runtime
                    .digit(
                        PORT,
                        DigitEvent::Digit {
                            digit: 'A',
                            now_ms: start.now_ms
                        }
                    )
                    .is_none()
            );
            let Some(DigitOutcome::Mapped(command)) = runtime.digit(
                PORT,
                DigitEvent::Unkey {
                    now_ms: start.now_ms,
                },
            ) else {
                panic!("operator report command");
            };
            let LinkEffect::CommandQueued(completion) =
                runtime.dispatch_mapping(PORT, command, start).unwrap()
            else {
                panic!("queued operator macro");
            };
            let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
            let mut owner = tx.acquire().unwrap();
            let mut pcm = [0.0; 52_800];
            let keyed = owner
                .state()
                .controller
                .process_audio(false, false, &[], &mut pcm);
            assert_eq!(keyed, admitted, "{actions} actions at depth {depth}");
            assert_eq!(pcm.iter().any(|sample| *sample != 0.0), admitted);

            let when = RuntimeClock {
                now_ms: start.now_ms + 1_100,
                ..start
            };
            let effect = runtime.advance_commands(PORT, when).unwrap();
            if admitted {
                let Some((effect, receipt)) = effect else {
                    panic!("nested status within the budget");
                };
                assert!(matches!(
                    effect.into_response(),
                    (LinkEffect::Telemetry(LinkAction::Status, None), true)
                ));
                receipt.settle(true);
                assert!(runtime.advance_commands(PORT, when).unwrap().is_none());
                assert_eq!(completion.outcome(), Some(MacroOutcome::Completed));
            } else {
                assert!(effect.is_none());
                assert_eq!(completion.outcome(), Some(MacroOutcome::Limit));
            }
            drop(owner);
            assert!(runtime.stop(when.now_ms));
        }
    }

    #[test]
    fn receiver_command_cues_only_local_notice_while_embedded_digits_wait() {
        use crate::{
            runtime::dtmf::DigitOutcome,
            schedule::{CivilTime, Weekday},
        };

        for (destination, on_air) in [("local", true), ("peers", false)] {
            let mut runtime = command_runtime(
                json!({
                    "inactivity_timeout_ms": 1500,
                    "mappings":{"notice":{"command":"A","action":"call_macro","macro":"notice","protected":false}}
                }),
                &[(
                    "macro",
                    "notice",
                    json!({"actions":[
                        {"action":"rx_mute_toggle","target":"port"},
                        {"action":"execute_dtmf","digits":"B"},
                        {"action":"message","message":"Control update.","destination":destination}
                    ]}),
                )],
            );
            runtime.incoming(PORT, "2000", true).unwrap();
            let start = RuntimeClock {
                civil: Some((
                    CivilTime::new(2026, 9, 15, Weekday::Tuesday, 9, 7).unwrap(),
                    0,
                )),
                ..clock()
            };
            let elapsed = |delta| RuntimeClock {
                now_ms: start.now_ms + delta,
                ..start
            };
            assert!(
                runtime
                    .digit(
                        PORT,
                        DigitEvent::Digit {
                            digit: 'A',
                            now_ms: start.now_ms
                        },
                    )
                    .is_none()
            );
            let Some(DigitOutcome::Mapped(command)) = runtime.digit(
                PORT,
                DigitEvent::Unkey {
                    now_ms: start.now_ms,
                },
            ) else {
                panic!("receiver macro");
            };
            let LinkEffect::CommandQueued(completion) =
                runtime.dispatch_mapping(PORT, command, start).unwrap()
            else {
                panic!("queued receiver macro");
            };
            let Some((LinkEffect::None, admission)) =
                runtime.advance_commands(PORT, start).unwrap()
            else {
                panic!("silent receive mute");
            };
            admission.settle(true);
            assert!(runtime.advance_commands(PORT, start).unwrap().is_none());
            assert_eq!(completion.outcome(), None);

            let (_, mut tx) = runtime.node(PORT).unwrap().register_audio().unwrap();
            let mut render = |pcm: &mut [f32]| {
                let keyed =
                    tx.acquire()
                        .unwrap()
                        .state()
                        .controller
                        .process_audio(false, false, &[], pcm);
                let audible = pcm.iter().any(|&sample| sample != 0.0);
                assert_eq!((keyed, audible), (on_air, on_air), "{destination}");
            };
            render(&mut [0.0; 52_800]);
            assert!(
                runtime
                    .advance_commands(PORT, elapsed(1499))
                    .unwrap()
                    .is_none()
            );

            let Some((LinkEffect::None, admission)) =
                runtime.advance_commands(PORT, elapsed(1500)).unwrap()
            else {
                panic!("the notice is queued after unmapped digits expire");
            };
            admission.settle(true);
            assert!(
                runtime
                    .advance_commands(PORT, elapsed(1500))
                    .unwrap()
                    .is_none()
            );
            assert_eq!(completion.outcome(), Some(MacroOutcome::Completed));
            render(&mut [0.0; 960]);
            let (events, lost, _) = runtime.node(PORT).unwrap().drain_telemetry_observations();
            assert!(!lost);
            assert!(events.iter().any(|event| {
                event.audience == destination
                    && event.phase == crate::controller::TelemetryPhase::Started
            }));

            runtime.node(PORT).unwrap().links().ended("2000");
            runtime.peer_detached(PORT, "2000", elapsed(1500).now_ms);
            assert!(runtime.stop(elapsed(1500).now_ms));
        }
    }

    #[test]
    fn unterminated_unmapped_injected_digits_release_the_program_at_inactivity() {
        let mut runtime = command_runtime(json!({"inactivity_timeout_ms":17}), &[]);
        let typed =
            prepare_runtime_action(&json!({"action":"execute_dtmf","digits":"123"})).unwrap();
        let begin = clock();
        let (_, LinkEffect::CommandQueued(completion)) = runtime
            .management_action(PORT.parse().unwrap(), "operator", &typed, begin)
            .unwrap()
        else {
            panic!("queued injected digits");
        };
        for delta in [0, 16] {
            let now = RuntimeClock {
                now_ms: begin.now_ms + delta,
                ..begin
            };
            assert!(runtime.advance_commands(PORT, now).unwrap().is_none());
            assert_eq!(completion.outcome(), None);
        }
        let expired = RuntimeClock {
            now_ms: begin.now_ms + 17,
            ..begin
        };
        assert!(runtime.advance_commands(PORT, expired).unwrap().is_none());
        assert_eq!(completion.outcome(), Some(MacroOutcome::Completed));
        assert!(
            runtime
                .node(PORT)
                .unwrap()
                .take_command_completion()
                .is_some_and(|record| matches!(record.source, CommandSource::Management(_)))
        );
        assert!(runtime.stop(expired.now_ms));
    }

    #[test]
    fn pending_startup_survives_an_unavailable_wall_clock_observation() {
        let mut runtime = startup_runtime();
        let unavailable = RuntimeClock {
            wall_seconds: -1,
            ..clock()
        };
        assert!(
            runtime
                .advance_commands(PORT, unavailable)
                .unwrap()
                .is_none()
        );
        assert!(
            runtime
                .node(PORT)
                .unwrap()
                .take_command_completion()
                .is_none()
        );
        finish_startup(&mut runtime);
        assert!(runtime.stop(clock().now_ms));
    }
}

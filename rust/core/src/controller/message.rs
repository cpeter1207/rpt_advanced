//! Bounded preparation handoff for recurring composed telemetry.

use super::{ControllerError, PreparedMedia};
use crate::audio::{MorseSwitch, PcmRead, PcmStreamReader};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
};

/// Identity retained through preparation, receive interruption, and retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageAttemptId {
    /// Controller/media generation, retained when only its device adapter changes.
    pub generation: u64,
    /// Monotonic sequence shared by this generation's configured recipes.
    pub sequence: u64,
}

/// Scalar request published by recurring playback; no strings cross from audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageRequest {
    /// Exact attempt to complete, including failed preparation.
    pub attempt: MessageAttemptId,
    /// Immutable recipe index, or no index for an on-demand clock or scheduled warning.
    pub content_index: Option<usize>,
}

/// Rejected preparation returned intact for control-side retry or destruction.
pub struct MessageCompletion {
    /// Requested attempt.
    pub attempt: MessageAttemptId,
    /// Caller-owned prepared media or its failure.
    pub result: Result<PreparedMedia, ControllerError>,
}

type Stream = Box<dyn PcmStreamReader>;

/// Existing scheduled composition retained on control until the radio is ready.
pub(crate) struct WarningRecipe {
    pub(crate) composition: crate::composition::Composition,
    pub(crate) ticket: crate::runtime::scheduler::EventTicket,
}

struct WarningPreparation {
    recipe: Arc<WarningRecipe>,
    initial: Option<(i64, Stream)>,
}

struct Ready {
    attempt: MessageAttemptId,
    wall_minute: i64,
    result: Result<Stream, ControllerError>,
}

struct ControlPort {
    alive: Arc<AtomicBool>,
    requests: Consumer<MessageRequest>,
    ready: Producer<Ready>,
    retired: Consumer<Stream>,
    waiting: Option<MessageAttemptId>,
    event: Option<crate::runtime::MessageEventIdentity>,
    warning: Option<WarningPreparation>,
}

/// Control-owned ports; each configured recipe has at most one outstanding stream.
pub(crate) struct MessagePreparation {
    generation: u64,
    sequence: Arc<AtomicU64>,
    wall_minute: Arc<AtomicI64>,
    ports: Vec<ControlPort>,
    next: usize,
}

impl MessagePreparation {
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            sequence: Arc::new(AtomicU64::new(0)),
            wall_minute: Arc::new(AtomicI64::new(i64::MIN)),
            ports: Vec::new(),
            next: 0,
        }
    }

    /// Allocate only at configuration admission, before the audio owner starts.
    pub fn register(&mut self, content_index: usize) -> Result<PreparedMedia, ControllerError> {
        self.register_with_event(content_index, None)
    }

    /// Retain a one-shot trigger on control while audio sees only the scalar request.
    pub(super) fn register_with_event(
        &mut self,
        content_index: usize,
        event: Option<crate::runtime::MessageEventIdentity>,
    ) -> Result<PreparedMedia, ControllerError> {
        let reader = self.register_reader(Some(content_index), event, None);
        let mut media = PreparedMedia::new_stream(reader)?;
        // Manual and recurring readers retain the same immutable recipe identity.
        media.8 = Some(content_index);
        Ok(media)
    }

    pub(super) fn register_clock(&mut self) -> Stream {
        self.register_reader(None, None, None)
    }

    pub(super) fn register_warning(
        &mut self,
        recipe: WarningRecipe,
        stream: Stream,
        wall_seconds: i64,
    ) -> Stream {
        self.register_reader(
            None,
            None,
            Some(WarningPreparation {
                recipe: Arc::new(recipe),
                initial: Some((wall_seconds, stream)),
            }),
        )
    }

    pub(super) fn update_clock(&self, wall_seconds: i64) {
        self.wall_minute
            .store(wall_seconds.div_euclid(60), Ordering::Release);
    }

    fn register_reader(
        &mut self,
        content_index: Option<usize>,
        event: Option<crate::runtime::MessageEventIdentity>,
        warning: Option<WarningPreparation>,
    ) -> Stream {
        let clock_notice = content_index.is_none() && warning.is_none();
        let (requests, receiver) = RingBuffer::new(1);
        let (ready, consumer) = RingBuffer::new(1);
        let (retired, reclaimer) = RingBuffer::new(1);
        let alive = Arc::new(AtomicBool::new(true));
        self.ports.push(ControlPort {
            alive: alive.clone(),
            requests: receiver,
            ready,
            retired: reclaimer,
            waiting: None,
            event,
            warning,
        });
        Box::new(MessageReader {
            alive,
            generation: self.generation,
            sequence: self.sequence.clone(),
            content_index,
            wall_minute: clock_notice.then(|| Arc::clone(&self.wall_minute)),
            prepared_minute: None,
            desired: None,
            outstanding: false,
            failed: false,
            stream: None,
            requests,
            ready: consumer,
            retired,
        })
    }

    pub fn take_request(&mut self) -> Option<MessageRequest> {
        // One-shot reply readers are returned through the existing status queue
        // before being dropped on control. Their bounded ports retire here too.
        self.ports.retain(|port| port.alive.load(Ordering::Acquire));
        if self.next >= self.ports.len() {
            self.next = 0;
        }
        for port in &mut self.ports {
            while let Ok(stream) = port.retired.pop() {
                drop(stream);
            }
        }
        for _ in 0..self.ports.len() {
            let index = self.next;
            self.next = (self.next + 1) % self.ports.len();
            let port = &mut self.ports[index];
            if let Ok(request) = port.requests.pop() {
                port.waiting = Some(request.attempt);
                return Some(request);
            }
        }
        None
    }

    pub(super) fn event(
        &self,
        attempt: MessageAttemptId,
    ) -> Option<&crate::runtime::MessageEventIdentity> {
        self.ports
            .iter()
            .find(|port| port.waiting == Some(attempt))?
            .event
            .as_ref()
    }

    pub(super) fn take_warning(
        &mut self,
        attempt: MessageAttemptId,
        wall_seconds: i64,
    ) -> Option<(Arc<WarningRecipe>, Option<Stream>)> {
        let warning = self
            .ports
            .iter_mut()
            .find(|port| port.waiting == Some(attempt))?
            .warning
            .as_mut()?;
        let initial = warning
            .initial
            .take()
            .filter(|(captured, _)| *captured == wall_seconds)
            .map(|(_, stream)| stream);
        Some((Arc::clone(&warning.recipe), initial))
    }

    pub fn complete(
        &mut self,
        attempt: MessageAttemptId,
        result: Result<PreparedMedia, ControllerError>,
    ) -> Result<(), Box<MessageCompletion>> {
        let Some(port) = self
            .ports
            .iter_mut()
            .find(|port| port.waiting == Some(attempt))
        else {
            return Err(Box::new(MessageCompletion { attempt, result }));
        };
        // A matching waiting credit proves the previous completion was consumed.
        // Only control converts the envelope or drops any of its other fields.
        let result = result.and_then(|mut media| media.0.take_stream().ok_or(ControllerError));
        let queued = port.ready.push(Ready {
            attempt,
            wall_minute: self.wall_minute.load(Ordering::Relaxed),
            result,
        });
        assert!(queued.is_ok());
        port.waiting = None;
        Ok(())
    }
}

/// Callback-safe facade preserving the controller's existing single-playback scheduler.
struct MessageReader {
    alive: Arc<AtomicBool>,
    generation: u64,
    sequence: Arc<AtomicU64>,
    content_index: Option<usize>,
    wall_minute: Option<Arc<AtomicI64>>,
    prepared_minute: Option<i64>,
    desired: Option<MessageAttemptId>,
    outstanding: bool,
    failed: bool,
    stream: Option<Stream>,
    requests: Producer<MessageRequest>,
    ready: Consumer<Ready>,
    retired: Producer<Stream>,
}

impl MessageReader {
    fn stale_minute(&self) -> bool {
        self.wall_minute
            .as_ref()
            .zip(self.prepared_minute)
            .is_some_and(|(clock, prepared)| clock.load(Ordering::Acquire) != prepared)
    }

    fn retire(&mut self, mut stream: Stream) {
        stream.cancel();
        // A new request is taken only after control reclaims the previous stream.
        let returned = self.retired.push(stream);
        assert!(returned.is_ok());
    }

    fn poll(&mut self) {
        if let Ok(ready) = self.ready.pop() {
            self.outstanding = false;
            match ready.result {
                Ok(mut stream) if self.desired == Some(ready.attempt) => {
                    self.prepared_minute = self.wall_minute.as_ref().map(|_| ready.wall_minute);
                    stream.start();
                    self.stream = Some(stream);
                }
                Ok(stream) => self.retire(stream),
                Err(_) if self.desired == Some(ready.attempt) => self.failed = true,
                Err(_) => {}
            }
        }
        if let Some(attempt) = self
            .desired
            .filter(|_| !self.failed && !self.outstanding && self.stream.is_none())
        {
            // The credit returns only when Ready is consumed, after control has
            // popped the prior request. Cancellation never resets that credit.
            let queued = self.requests.push(MessageRequest {
                attempt,
                content_index: self.content_index,
            });
            assert!(queued.is_ok());
            self.outstanding = true;
        }
    }
}

impl PcmStreamReader for MessageReader {
    fn rewind(&mut self) {
        if let Some(stream) = &mut self.stream {
            stream.rewind();
        }
    }

    fn defer_before_output(&mut self) -> bool {
        self.cancel();
        true
    }

    fn start(&mut self) {
        self.cancel();
        self.failed = false;
        self.desired = self
            .sequence
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()
            .map(|sequence| MessageAttemptId {
                generation: self.generation,
                sequence,
            });
        self.failed = self.desired.is_none();
        self.poll();
    }

    fn render(&mut self, output: &mut [f32]) -> PcmRead {
        self.poll();
        if self.stale_minute() {
            self.start();
            return PcmRead::Pending;
        }
        if self.failed {
            return PcmRead::Failed;
        }
        let result = self
            .stream
            .as_mut()
            .map_or(PcmRead::Pending, |stream| stream.render(output));
        if self.stale_minute() {
            output.fill(0.0);
            self.start();
            return PcmRead::Pending;
        }
        if matches!(result, PcmRead::Samples(n) | PcmRead::FinalSamples(n) if n > 0) {
            // Once the greeting or time has begun, let that announcement finish.
            self.prepared_minute = None;
        }
        result
    }

    fn select_morse_fallback(&mut self) -> MorseSwitch {
        self.poll();
        if self.stale_minute() {
            self.start();
            return MorseSwitch::Pending;
        }
        if self.failed {
            MorseSwitch::Unavailable
        } else {
            self.stream.as_mut().map_or(MorseSwitch::Pending, |stream| {
                stream.select_morse_fallback()
            })
        }
    }

    fn cancel(&mut self) {
        self.desired = None;
        self.prepared_minute = None;
        if let Some(stream) = self.stream.take() {
            self.retire(stream);
        }
        self.poll();
    }
}

impl Drop for MessageReader {
    fn drop(&mut self) {
        self.cancel();
        self.alive.store(false, Ordering::Release);
    }
}

#[cfg(test)]
#[path = "message_tests.rs"]
mod tests;

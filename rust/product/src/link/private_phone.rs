//! Private call transport on its native registered executor. Only its exact
//! reply queue reaches this encoder. Authentication and command execution own
//! the other endpoints on ordinary product control.
#[cfg(target_os = "linux")]
use super::session::status::ReceiveStatus;
use super::{
    dispatcher::PeerWake,
    outbound::Outbound,
    private_radio::Radio,
    ring::InboundObserver,
    status_audio::{DecodedMeter, PeerMeasurements, PeerReaders},
};
use crate::{Error, phone::PrivatePhoneReply, services::PeerIo};
use rpt_advanced_core::{
    audio::{AudioSpan, LinkAudioProducer, LinkAudioQueue, PlaybackOutcome},
    link::PeerReply,
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[path = "private_receive.rs"]
mod receive;
pub(crate) use receive::Digit;
use receive::Receive;
use std::sync::atomic::AtomicU64;

const GENERATED_FRAMES: usize = 960;
const GENERATED_NS: u64 = 20_000_000;

/// Map the immutable station source time from the engine epoch to the call clock.
fn station_birth(born: Option<u64>, host_now: u64, call_now: u64) -> Option<u64> {
    // A predicted callback time or queued suffix can be ahead of this owner.
    // Preserve that time so Outbound can wait without losing the span.
    let translated = i128::from(born?) + i128::from(call_now) - i128::from(host_now);
    u64::try_from(translated).ok()
}

/// The redirected route and observer share the private serial owner's handoff.
#[derive(Default)]
pub(super) struct RedirectSlot {
    pub(super) pending: Option<Radio>,
    installed: Option<(InboundObserver, Arc<AtomicBool>)>,
}

impl RedirectSlot {
    fn take_next(slot: &Mutex<Self>) -> Result<(Option<Radio>, bool), Error> {
        let mut redirect = match slot.try_lock() {
            Ok(redirect) => redirect,
            Err(TryLockError::WouldBlock) => return Ok((None, true)),
            Err(TryLockError::Poisoned(_)) => return Err(Error::Operation),
        };
        let new = redirect.pending.take();
        if let Some(route) = &new {
            redirect.installed = Some((route.incoming.observer(), Arc::clone(&route.installed)));
        }
        Ok((new, false))
    }

    fn observation(&self) -> Option<InboundObserver> {
        let (observer, installed) = self.installed.as_ref()?;
        // The callback releases the redirect lock before activating the route.
        installed.load(Ordering::Acquire).then(|| observer.clone())
    }
}

struct Recording {
    frames: Vec<f32>,
    maximum: usize,
    failed: bool,
}
type RecordingSlot = Arc<Mutex<Option<Recording>>>;

pub(crate) struct Control {
    pub(crate) rate: u32,
    pub(super) redirect: Arc<Mutex<RedirectSlot>>,
    recording: RecordingSlot,
    replies: Producer<PrivatePhoneReply>,
    digits: Consumer<Digit>,
    last_processed: u64,
    settled: Arc<AtomicU64>,
    pub(crate) wake: PeerWake,
    stop: Arc<AtomicBool>,
    meters: PeerReaders,
    #[cfg(target_os = "linux")]
    pub(super) receive_status: Arc<ReceiveStatus>,
}
impl Control {
    pub(crate) fn status_meters(&self, call_generation: u64) -> PeerMeasurements {
        let observer = self
            .redirect
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .observation();
        PeerMeasurements {
            native_ingress: observer
                .filter(|observer| !observer.signals().ended())
                .and_then(|observer| observer.native_ingress()),
            ..self.meters.readings(Some(call_generation))
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn next_receive_status(&self) -> Option<(u64, bool)> {
        self.receive_status.next()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn receive_status_lost(&self) -> bool {
        self.receive_status.lost()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn discard_receive_status(&self) {
        self.receive_status.discard();
    }

    pub(crate) fn start_recording(&self, native_frames: usize) {
        let rate = u64::from(self.rate);
        let maximum = usize::try_from(native_frames as u64 * rate / 48_000).unwrap_or(0);
        *self
            .recording
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(Recording {
            frames: Vec::new(),
            maximum,
            failed: false,
        });
    }

    pub(crate) fn finish_recording(&self) -> Option<(u32, Vec<f32>)> {
        let recording = self
            .recording
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()?;
        (!recording.failed && !recording.frames.is_empty()).then_some((self.rate, recording.frames))
    }

    pub(crate) fn send(&mut self, reply: PrivatePhoneReply) -> Result<(), Error> {
        self.replies.push(reply).map_err(|_| Error::Allocation)?;
        self.wake.notify();
        Ok(())
    }
    pub(crate) fn collection_ended(&self) {
        if self.settled.swap(self.last_processed, Ordering::AcqRel) != self.last_processed {
            self.wake.notify();
        }
    }
    /// Bound each control turn to the digits already queued for this caller.
    pub(crate) fn drain_digits(&mut self) -> impl Iterator<Item = Digit> + '_ {
        let pending = self.digits.slots();
        (0..pending).map_while(move |_| {
            let digit = self.digits.pop().ok()?;
            self.last_processed = digit.revision;
            Some(digit)
        })
    }
}
impl Drop for Control {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake.notify();
        #[cfg(test)]
        if crate::fixture::WATCH_PHONE_PCM.load(Ordering::Relaxed) {
            eprintln!("private PHONE retirement: control stop published and owner notified");
        }
    }
}

pub(super) struct Session {
    pub(super) io: PeerIo,
    pub(super) reply: PeerReply,
    pub(crate) wake: PeerWake,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) epoch: Instant,
    redirect: Arc<Mutex<RedirectSlot>>,
    radio: Option<Radio>,
    recording: RecordingSlot,
    public_media: bool,
    incoming: Consumer<PrivatePhoneReply>,
    current: Option<PrivatePhoneReply>,
    playing_revision: Option<u64>,
    prompt_losses: Option<u64>,
    receive: Receive,
    decoded_meter: DecodedMeter,
    output: LinkAudioProducer,
    outbound: Outbound,
    samples: [f32; GENERATED_FRAMES],
    next_position: u64,
    next_ns: u64,
}
impl Session {
    pub(super) fn new(
        io: PeerIo,
        reply: PeerReply,
        epoch: Instant,
        capacity: usize,
    ) -> Result<(Self, Control), Error> {
        if io.async_owner().is_none()
            || !io.source_media()
            || reply.phone_source().is_none()
            || capacity == 0
        {
            return Err(Error::Admission);
        }
        let (output, input) = LinkAudioQueue::new(GENERATED_FRAMES, 1)
            .map_err(|_| Error::Allocation)?
            .into_endpoints();
        let rate = io.rate();
        let mut outbound = Outbound::private(rate, input, reply.clone())?;
        let egress_meters = outbound.status_meters(io.prepared_media());
        let (decoded_meter, decoded_reader) = DecodedMeter::new(rate);
        let (replies, incoming) = RingBuffer::new(capacity);
        let (digits, received) = RingBuffer::new(64);
        let settled = Arc::new(AtomicU64::new(0));
        let receive = Receive::new(
            io.rate(),
            io.phone_digits().ok_or(Error::Admission)?,
            digits,
            Arc::clone(&settled),
        )?;
        let stop = Arc::new(AtomicBool::new(false));
        let wake = PeerWake::default();
        let redirect = Arc::new(Mutex::new(RedirectSlot::default()));
        let recording = Arc::new(Mutex::new(None));
        let control = Control {
            recording: recording.clone(),
            rate: io.rate(),
            redirect: Arc::clone(&redirect),
            replies,
            digits: received,
            last_processed: 0,
            settled,
            wake: wake.clone(),
            stop: Arc::clone(&stop),
            meters: PeerReaders::new(rate, decoded_reader, egress_meters),
            #[cfg(target_os = "linux")]
            receive_status: Arc::new(ReceiveStatus::default()),
        };
        Ok((
            Self {
                io,
                reply,
                wake,
                stop,
                epoch,
                incoming,
                redirect,
                radio: None,
                recording,
                public_media: false,
                current: None,
                playing_revision: None,
                prompt_losses: None,
                receive,
                decoded_meter,
                output,
                outbound,
                samples: [0.; GENERATED_FRAMES],
                next_position: 0,
                next_ns: 0,
            },
            control,
        ))
    }
    fn queue_audio(&mut self, span: AudioSpan, count: usize) -> Result<(), Error> {
        if self.output.write(span, &self.samples[..count]) != 0 {
            #[cfg(test)]
            if crate::fixture::WATCH_PHONE_PCM.load(Ordering::Relaxed) {
                eprintln!("private PHONE write rejected: call output queue");
            }
            return Err(Error::Write);
        }
        Ok(())
    }

    fn queue_generated(&mut self, now: u64, count: usize) -> Result<(), Error> {
        let start = if self.next_ns == 0 { now } else { self.next_ns };
        // Advance on the same native timeline, including intervals without
        // PCM. Skip missed slots without trying to send a burst to catch up.
        let skipped = now.saturating_sub(start) / GENERATED_NS;
        let slot = start + skipped * GENERATED_NS;
        let position = self
            .next_position
            .checked_add(skipped * GENERATED_FRAMES as u64)
            .ok_or(Error::Write)?;
        let frames = if count == 0 { GENERATED_FRAMES } else { count } as u64;
        self.next_position = position.checked_add(frames).ok_or(Error::Write)?;
        self.next_ns = slot.saturating_add(frames * 1_000_000_000 / 48_000);
        if count != 0 {
            let source = self.reply.phone_source().ok_or(Error::Admission)?;
            let span = AudioSpan {
                generation: source.call_generation(),
                burst: 0,
                source_start: position,
                stream: source.ingress(),
                born_ns: Some(slot),
            };
            self.queue_audio(span, count)?;
        }
        Ok(())
    }

    fn step(&mut self) -> Result<(), Error> {
        if self.stop.load(Ordering::Acquire) || self.reply.ended() {
            return Err(Error::Hangup);
        }
        let now_ms = self.epoch.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        #[cfg(target_os = "linux")]
        if let Some(radio) = &mut self.radio {
            radio.observe_at(now_ms);
        }
        let (new, retry_redirect) = RedirectSlot::take_next(&self.redirect)?;
        if let Some(new) = new {
            self.decoded_meter.discontinuity();
            #[cfg(target_os = "linux")]
            let new = {
                let mut new = new;
                new.observe_at(now_ms);
                new
            };
            new.activate();
            self.radio = Some(new);
        } else if retry_redirect
            && self
                .radio
                .as_ref()
                .is_some_and(|old| old.incoming.signals().ended())
        {
            self.decoded_meter.discontinuity();
            self.radio = None;
        }
        let public_media = self.reply.phone_media_allowed();
        if self.public_media && !public_media {
            // Retire any pending station packet before starting caller-private PCM.
            self.outbound.private_stream(None, None)?;
            self.outbound.cancel_private_prompt(&mut self.io)?;
        }
        self.public_media = public_media;
        self.receive.settle(self.radio.as_mut());
        let now = self.io.private_now()?;
        let radio = &mut self.radio;
        let receipt = radio.as_mut().map_or(0, |route| route.begin(now));
        let mut failure = None;
        let outgoing = self.reply.outgoing_phone();
        let closed = self.io.read_private(&mut |input| {
            if failure.is_some() {
                return 0;
            }
            use crate::services::phone_media::Input;
            let offered = match &input {
                Input::Audio { start, pcm, .. } => Some((*start, *pcm)),
                Input::Discontinuity | Input::Gap { .. } => {
                    self.decoded_meter.discontinuity();
                    None
                }
                _ => None,
            };
            let accepted = if outgoing {
                match (radio.as_mut(), input) {
                    (_, Input::Digit(_)) => Ok(1),
                    (Some(radio), input) => radio.input(input, now, receipt),
                    (None, Input::Audio { pcm, .. }) => Ok(pcm.len()),
                    (None, Input::Gap { count, .. }) => Ok(count as usize),
                    (None, _) => Ok(1),
                }
            } else {
                self.receive
                    .input(input, radio.as_mut(), now, receipt, now_ms)
            };
            let meter_credit = radio.as_mut().and_then(Radio::take_meter_credit);
            match accepted {
                Ok(credit) => {
                    if let Some((start, pcm)) = offered {
                        // Both ingress paths return a bounded prefix of this offer.
                        let accepted = &pcm[..credit];
                        if !self.reply.phone_media_allowed()
                            && self.reply.phone_authenticated()
                            && let Ok(mut slot) = self.recording.try_lock()
                            && let Some(recording) =
                                slot.as_mut().filter(|recording| !recording.failed)
                        {
                            if accepted.len()
                                > recording.maximum.saturating_sub(recording.frames.len())
                                || recording.frames.try_reserve(accepted.len()).is_err()
                            {
                                recording.failed = true;
                            } else {
                                recording.frames.extend_from_slice(accepted);
                            }
                        }
                        if let Some((generation, epoch)) = meter_credit {
                            self.decoded_meter.accept(
                                generation,
                                epoch,
                                Some(start),
                                now_ms,
                                accepted,
                            );
                        }
                    }
                    credit
                }
                Err(error) => {
                    failure = Some(error);
                    0
                }
            }
        })?;
        if let Some(error) = failure {
            return Err(error);
        }
        if closed || self.reply.ended() {
            return Err(Error::Hangup);
        }
        let revision = self.receive.revision();
        if self.current.as_ref().is_some_and(|current| {
            current.voice_cancelled()
                || !current.voice_prompt()
                    && self
                        .playing_revision
                        .is_some_and(|started| Some(started) != revision)
        }) {
            self.outbound.cancel_private_prompt(&mut self.io)?;
            self.current = None;
            self.playing_revision = None;
            self.prompt_losses = None;
        }
        if self.current.is_none() {
            self.current = self.incoming.pop().ok();
        }
        if self
            .current
            .as_ref()
            .is_some_and(|item| item.voice_cancelled() || item.obsolete_before_output(revision))
        {
            self.current = None;
            self.prompt_losses = None;
        }
        let now = self.io.private_now()?;
        if now >= self.next_ns
            && self.outbound.ready_for_private_input()
            && let Some(item) = &mut self.current
            && item.outcome() == PlaybackOutcome::Active
        {
            self.outbound.private_stream(None, None)?;
            if item.tracks_login_prompt() {
                self.prompt_losses
                    .get_or_insert_with(|| self.outbound.private_losses());
            }
            let count = item.render(false, &mut self.samples);
            let active = item.outcome() == PlaybackOutcome::Active;
            if count != 0 {
                self.playing_revision = revision;
            }
            if count != 0 || active {
                self.queue_generated(now, count)?;
            }
        }
        if self.current.is_none() && self.outbound.ready_for_private_input() {
            let mut station_queued = false;
            if let Some(radio) = &mut self.radio {
                if let Some(mut item) = radio.outgoing.read_span(&mut self.samples) {
                    let host_now =
                        u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    item.span.born_ns = station_birth(item.span.born_ns, host_now, now);
                    if let Some(clock) = radio
                        .clock
                        .as_ref()
                        .filter(|clock| clock.stream() == item.span.stream)
                    {
                        if self.reply.phone_media_allowed() && item.span.born_ns.is_some() {
                            self.outbound
                                .private_stream(Some(clock), radio.station_owner.as_ref())?;
                            self.queue_audio(item.span, item.frames)?;
                            station_queued = true;
                        }
                    }
                }
            }
            if outgoing && !station_queued && now >= self.next_ns && self.outbound.private_idle() {
                self.outbound.private_stream(None, None)?;
                self.samples.fill(0.0);
                self.queue_generated(now, GENERATED_FRAMES)?;
            }
        }
        let send = self.outbound.step(&mut self.io, now_ms)?;
        // Keep every prompt's ownership through its last native packet interval.
        if send.is_none()
            && let Some(item) = self
                .current
                .take_if(|item| item.outcome() != PlaybackOutcome::Active)
        {
            self.playing_revision = None;
            if self.prompt_losses.take() == Some(self.outbound.private_losses())
                && item.outcome() == PlaybackOutcome::Succeeded
            {
                let played = self.epoch.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                item.played_login_prompt(played, revision);
            }
        }
        let ready = self.outbound.ready_for_private_input();
        let render = (ready
            && (self
                .current
                .as_ref()
                .is_some_and(|item| item.outcome() == PlaybackOutcome::Active)
                || (self.current.is_none() && !self.incoming.is_empty())
                || (outgoing && self.outbound.private_idle())))
        .then_some(self.next_ns);
        let now = self.io.private_now()?;
        // Revisit queued station PCM one span at a time after a prompt or an
        // expired send. Every span keeps the existing birth and permit checks.
        let station = (ready
            && self.current.is_none()
            && self
                .radio
                .as_mut()
                .is_some_and(|radio| radio.outgoing.peek_span().is_some()))
        .then_some(now);
        // A notification may have led to this conflicted turn. Retry on the
        // existing media cadence even if the call otherwise has no pending work.
        let redirect = retry_redirect.then_some(now.saturating_add(GENERATED_NS));
        self.io.set_deadline(
            send.into_iter()
                .chain(render)
                .chain(station)
                .chain(redirect)
                .chain(self.radio.as_ref().and_then(|radio| radio.deadline(now)))
                .min()
                .map_or(u64::MAX, |at| at.saturating_sub(now)),
        )
    }
}
pub(super) unsafe extern "C" fn step(context: *mut c_void) -> i32 {
    let Some(owner) = (unsafe { context.cast::<Session>().as_mut() }) else {
        return -1;
    };
    let result = catch_unwind(AssertUnwindSafe(|| owner.step()));
    if matches!(result, Ok(Ok(()))) {
        return 0;
    }
    #[cfg(test)]
    if crate::fixture::WATCH_PHONE_PCM.load(Ordering::Relaxed) {
        match result {
            Ok(Err(error)) => eprintln!("private PHONE callback terminal category {error:?}"),
            Err(_) => eprintln!("private PHONE callback terminal category panic"),
            Ok(Ok(())) => unreachable!(),
        }
    }
    owner.reply.retire();
    owner.stop.store(true, Ordering::Release);
    -1
}

/// Let command tests drain the real transport queue without a wall-clock executor.
#[cfg(test)]
pub(crate) struct FixtureReplies(Session);

#[cfg(test)]
impl FixtureReplies {
    pub(crate) fn open(
        io: PeerIo,
        reply: PeerReply,
        capacity: usize,
    ) -> Result<(Self, Control), Error> {
        let (session, control) = Session::new(io, reply, Instant::now(), capacity)?;
        Ok((Self(session), control))
    }

    pub(crate) fn pop(&mut self) -> Option<PrivatePhoneReply> {
        self.0.incoming.pop().ok()
    }
}

#[cfg(test)]
#[path = "phone_receive_epoch_tests.rs"]
mod receive_epoch_tests;

#[cfg(test)]
mod cadence_tests {
    use super::*;
    use crate::link::{
        ring::{InboundConsumer, InboundPolicy, InboundRing},
        source_clock::SourceClock,
    };
    use rpt_advanced_core::{
        config::resources::profiles::{PhoneLatencyTiming, PhoneVadSettings, VadMode},
        link::PeerSignals,
    };

    pub(super) fn redirected_route(activity: &Arc<PeerSignals>) -> (Radio, InboundConsumer) {
        redirected_route_with_vad(activity, false)
    }

    fn redirected_route_with_vad(
        activity: &Arc<PeerSignals>,
        enabled: bool,
    ) -> (Radio, InboundConsumer) {
        let (writer, reader) =
            InboundRing::redirected(8000, InboundPolicy::Phone, &activity.reply_target()).unwrap();
        let (_, egress) = LinkAudioQueue::new(960, 2).unwrap().into_endpoints();
        let route = Radio::new(
            writer,
            egress,
            Arc::clone(activity),
            PhoneVadSettings {
                enabled,
                mode: VadMode::Continuous,
                hang_ms: 100,
            },
            PhoneLatencyTiming {
                target_latency_ms: 250,
                maximum_latency_ms: 500,
            },
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
        (route, reader)
    }

    #[test]
    fn private_phone_construction_requires_a_source_reply_and_output_capacity() {
        // A provider turn without a live session has no audio owner.
        assert_eq!(unsafe { step(std::ptr::null_mut()) }, -1);
        use crate::link::session::tests::{peer, peer_with_async, private_phone_peer_on};
        use rpt_advanced_core::link::{PhoneAccountId, PhoneCallId, PhoneSource};

        let source = PhoneSource::new(
            PhoneAccountId::new("fixture-account").unwrap(),
            1,
            PhoneCallId::new([1; 16]).unwrap(),
            1,
            1,
        )
        .unwrap();
        let phone = PeerSignals::for_phone(source);
        let ordinary = PeerSignals::new();
        let now = Instant::now();
        for ((io, provider), reply, capacity) in [
            (peer(8_000), phone.reply_target(), 1),
            (peer_with_async(8_000, true), phone.reply_target(), 1),
            (private_phone_peer_on("1000"), ordinary.reply_target(), 1),
            (private_phone_peer_on("1000"), phone.reply_target(), 0),
        ] {
            assert!(matches!(
                Session::new(io, reply, now, capacity),
                Err(Error::Admission)
            ));
            assert_eq!(provider.lock().unwrap().drops, 1);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_caller_digit_batch_does_not_consume_newer_native_events() {
        use crate::{link::session::tests::private_phone_peer_on, services::phone_media::Input};
        use rpt_advanced_core::link::PhoneSource;

        let (io, _) = private_phone_peer_on("1000");
        let (account, call) = io.generations();
        let source = PhoneSource::new(
            io.phone_account().unwrap().clone(),
            account,
            io.identity().call_id().unwrap(),
            call,
            1,
        )
        .unwrap();
        let activity = PeerSignals::for_reverse_phone(source);
        let (mut session, mut control) =
            Session::new(io, activity.reply_target(), Instant::now(), 2).unwrap();
        let event = |session: &mut Session, symbol, received| {
            assert_eq!(
                session
                    .receive
                    .input(Input::Digit(symbol), None, 0, 0, received),
                Ok(1)
            );
        };
        let coordinates = |digit: Digit| (digit.symbol, digit.received, digit.revision);
        assert!(control.drain_digits().next().is_none());
        event(&mut session, '1', 20);
        event(&mut session, '2', 40);
        let mut batch = control.drain_digits();
        assert_eq!(batch.next().map(coordinates), Some(('1', 20, 1)));
        event(&mut session, '3', 60);
        assert_eq!(batch.next().map(coordinates), Some(('2', 40, 2)));
        assert!(batch.next().is_none());
        drop(batch);

        control.collection_ended();
        assert_eq!(control.settled.load(Ordering::Acquire), 2);
        assert_eq!(
            control.drain_digits().map(coordinates).collect::<Vec<_>>(),
            [('3', 60, 3)]
        );
        control.collection_ended();
        assert_eq!(control.settled.load(Ordering::Acquire), 3);
    }

    #[test]
    fn private_discontinuity_waits_for_mute_credit_before_restarting_the_same_call() {
        use crate::link::ring::MuteSpan;
        use crate::services::phone_media::Input;
        use rpt_advanced_core::link::{PhoneAccountId, PhoneCallId, PhoneSource};

        let source = PhoneSource::new(
            PhoneAccountId::new("native-account").unwrap(),
            3,
            PhoneCallId::new([7; 16]).unwrap(),
            5,
            9,
        )
        .unwrap();
        let generation = source.call_generation();
        let activity = Arc::new(PeerSignals::for_phone(source));
        assert!(activity.authenticate_phone());
        let (mut radio, mut reader) = redirected_route(&activity);
        radio.activate();
        let now = 1_000_000_000;
        let epoch = radio.begin(now);
        let audio = |route: &mut Radio, start, pcm: &[f32]| {
            route.input(
                Input::Audio {
                    start,
                    pcm,
                    born_ns: Some(now),
                    concealed: false,
                },
                now,
                epoch,
            )
        };
        for start in (0..640).step_by(160) {
            assert_eq!(audio(&mut radio, start, &[0.25; 160]), Ok(160));
        }
        assert!(radio.incoming.signals().output_radio_keyed(epoch));
        // The native queue retains disjoint source-time mute intervals until the reader runs.
        assert!((0..512).step_by(2).any(|start| {
            radio
                .incoming
                .mute(
                    generation,
                    &[MuteSpan {
                        start,
                        end: start + 1,
                    }],
                )
                .unwrap()
                == 0
        }));
        assert_eq!(radio.input(Input::Discontinuity, now, epoch), Ok(0));
        assert!(!radio.incoming.signals().output_radio_keyed(epoch));
        assert!(radio.deadline(now).is_none());
        reader.render_timed_sample().unwrap();
        assert_eq!(radio.input(Input::Discontinuity, now, epoch), Ok(1));
        for start in (0..960).step_by(160) {
            assert_eq!(audio(&mut radio, start, &[-0.5; 160]), Ok(160));
            assert_eq!(radio.take_meter_credit(), Some((generation, epoch)));
        }
        assert!(radio.incoming.signals().output_radio_keyed(epoch));
        let mut saw_retired = false;
        let mut heard_successor = false;
        for _ in 0..10_000 {
            let output = reader.render_timed_sample().unwrap();
            let timing = output.provenance.unwrap();
            let Some(pos) = timing
                .position
                .filter(|p| !p.negative && p.generation == generation)
            else {
                continue;
            };
            if (540..620).contains(&pos.frame) {
                assert!(timing.muted);
                assert_eq!(output.sample, 0.0);
                saw_retired = true;
            }
            if (800..960).contains(&pos.frame) {
                assert!(timing.real && !timing.muted && output.sample < -0.1);
                heard_successor = true;
                break;
            }
        }
        assert!(saw_retired && heard_successor);
    }

    #[test]
    fn contended_redirect_keeps_media_live_until_the_next_turn_installs() {
        use crate::services::phone_media::Input;
        use rpt_advanced_core::link::{PhoneAccountId, PhoneCallId, PhoneSource};

        let source = PhoneSource::new(
            PhoneAccountId::new("native-account").unwrap(),
            3,
            PhoneCallId::new([7; 16]).unwrap(),
            5,
            9,
        )
        .unwrap();
        let activity = Arc::new(PeerSignals::for_phone(source));
        assert!(activity.authenticate_phone());
        let (mut current, _current_reader) = redirected_route(&activity);
        let (replacement, _replacement_reader) = redirected_route(&activity);
        let replacement_observer = replacement.incoming.observer();
        let installed = Arc::clone(&replacement.installed);
        current.activate();
        let slot = Mutex::new(RedirectSlot {
            pending: Some(replacement),
            installed: Some((current.incoming.observer(), Arc::clone(&current.installed))),
        });

        let held = slot.lock().unwrap();
        let (next, retry) = RedirectSlot::take_next(&slot).unwrap();
        assert!(next.is_none() && retry);
        assert!(!installed.load(Ordering::Acquire));
        let now = 1_000_000_000;
        let receipt = current.begin(now);
        assert_eq!(
            current.input(
                Input::Audio {
                    start: 0,
                    pcm: &[0.25; 160],
                    born_ns: Some(now),
                    concealed: false,
                },
                now,
                receipt,
            ),
            Ok(160)
        );
        drop(held);

        let (next, retry) = RedirectSlot::take_next(&slot).unwrap();
        assert!(!retry);
        let replacement = next.unwrap();
        assert!(!installed.load(Ordering::Acquire));
        assert!(slot.lock().unwrap().observation().is_none());
        replacement.activate();
        assert!(installed.load(Ordering::Acquire));
        assert!(
            slot.lock()
                .unwrap()
                .observation()
                .unwrap()
                .same_generation(&replacement_observer)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detached_phone_can_record_again_after_a_draft_exceeds_its_limit() {
        use crate::link::session::tests::{Input, private_phone_peer_on};
        use rpt_advanced_core::link::PhoneSource;

        let (io, provider) = private_phone_peer_on("1000");
        let (account_generation, call_generation) = io.generations();
        let source = PhoneSource::new(
            io.phone_account().unwrap().clone(),
            account_generation,
            io.identity().call_id().unwrap(),
            call_generation,
            1,
        )
        .unwrap();
        let activity = Arc::new(PeerSignals::for_reverse_phone(source));
        assert!(activity.authenticate_phone());
        let reply = activity.reply_target();
        let (mut session, control) = Session::new(io, reply.clone(), Instant::now(), 2).unwrap();

        let (route, _retired_reader) = redirected_route(&activity);
        let old = route.incoming.observer();
        control.redirect.lock().unwrap().pending = Some(route);
        session.step().unwrap();
        assert!(session.public_media);
        assert!(session.radio.is_some());

        {
            let _observing = control.redirect.lock().unwrap();
            session.step().unwrap();
            assert!(session.radio.is_some());

            // A retired station generation can precede the next redirect observation.
            old.signals().reply_target().retire();
            activity.set_reverse_phone_attachment(false);
            session.step().unwrap();
        }
        assert!(session.radio.is_none());
        assert!(!session.public_media);
        assert!(reply.phone_authenticated());

        control.start_recording(1_920);
        provider.lock().unwrap().input.extend([
            Input::Audio(vec![0.125; 160]),
            Input::Audio(vec![0.25; 160]),
            Input::Audio(vec![0.375; 160]),
            Input::Audio(vec![0.5; 160]),
        ]);
        for _ in 0..4 {
            session.step().unwrap();
        }
        {
            let capture = control.recording.lock().unwrap();
            let draft = capture.as_ref().unwrap();
            assert_eq!(draft.frames.len(), 320);
            assert!(draft.failed);
        }
        assert!(control.finish_recording().is_none());

        control.start_recording(1_920);
        provider
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.125; 160]));
        crate::fixture::fail_allocation(160 * std::mem::size_of::<f32>(), || session.step())
            .unwrap();
        {
            let capture = control.recording.lock().unwrap();
            let draft = capture.as_ref().unwrap();
            assert!(draft.frames.is_empty());
            assert!(draft.failed);
        }
        assert!(control.finish_recording().is_none());

        control.start_recording(1_920);
        provider
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.125; 160]));
        {
            let capture = control.recording.lock().unwrap();
            session.step().unwrap();
            let draft = capture.as_ref().unwrap();
            assert!(draft.frames.is_empty());
            assert!(!draft.failed);
        }
        provider.lock().unwrap().input.extend([
            Input::Audio(vec![0.25; 160]),
            Input::Gap(160),
            Input::Audio(vec![-0.25; 160]),
        ]);
        for _ in 0..3 {
            session.step().unwrap();
        }
        let (rate, samples) = control.finish_recording().unwrap();
        assert_eq!(rate, 8_000);
        assert_eq!(samples, [[0.25; 160], [-0.25; 160]].concat());
        assert!(reply.phone_authenticated());
        let provider = provider.lock().unwrap();
        assert!(provider.input.is_empty());
        assert!(provider.prepared.iter().all(|(bytes, _)| bytes.is_empty()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn station_playout_requires_the_current_timed_stream_and_attachment() {
        use crate::link::session::tests::private_phone_peer_on;
        use rpt_advanced_core::link::PhoneSource;

        let (io, provider) = private_phone_peer_on("1000");
        let (account_generation, call_generation) = io.generations();
        let source = PhoneSource::new(
            io.phone_account().unwrap().clone(),
            account_generation,
            io.identity().call_id().unwrap(),
            call_generation,
            1,
        )
        .unwrap();
        let activity = Arc::new(PeerSignals::for_reverse_phone(source));
        assert!(activity.authenticate_phone());
        let epoch = Instant::now();
        let reply = activity.reply_target();
        let (mut session, control) = Session::new(io, reply.clone(), epoch, 2).unwrap();

        let (mut route, _station_receive) = redirected_route(&activity);
        let clock = Arc::new(SourceClock::new(epoch));
        clock.restart();
        route.bind(Arc::clone(&clock));
        let (mut station, queue) = LinkAudioQueue::new(GENERATED_FRAMES, 1)
            .unwrap()
            .into_endpoints();
        route.outgoing = queue;
        control.redirect.lock().unwrap().pending = Some(route);
        session.step().unwrap();
        assert!(session.public_media);

        let mut queue_station = |stamp: super::super::source_clock::Stamp, sample| {
            assert_eq!(
                station.write(
                    AudioSpan {
                        stream: stamp.stream,
                        source_start: stamp.sample,
                        born_ns: stamp.born_ns,
                        ..AudioSpan::default()
                    },
                    &[sample; GENERATED_FRAMES],
                ),
                0
            );
        };

        // The first callback can precede its clock mapping. Reopening also
        // leaves an old, timestamped span behind.
        let unstamped = clock.advance(0);
        assert!(unstamped.born_ns.is_none());
        queue_station(unstamped, 0.25);
        session.step().unwrap();
        clock.observe();
        let previous = clock.advance(GENERATED_FRAMES);
        assert!(previous.born_ns.is_some());
        clock.restart();
        queue_station(previous, 0.5);
        session.step().unwrap();

        // Already-queued station PCM must also stop when the caller returns
        // to the private menu before that span is read.
        clock.advance(0);
        clock.observe();
        let current = clock.advance(GENERATED_FRAMES);
        assert!(current.born_ns.is_some());
        queue_station(current, 0.75);
        activity.set_reverse_phone_attachment(false);
        session.step().unwrap();
        assert!(session.radio.is_some());
        assert!(!session.public_media);
        assert!(
            provider
                .lock()
                .unwrap()
                .prepared
                .iter()
                .all(|(bytes, _)| bytes.is_empty())
        );

        // A fresh timed span can reach the same provider after reattachment.
        activity.set_reverse_phone_attachment(true);
        clock.advance(0);
        clock.observe();
        queue_station(clock.advance(GENERATED_FRAMES), 0.125);
        let deadline = Instant::now() + std::time::Duration::from_millis(200);
        loop {
            session.step().unwrap();
            if provider
                .lock()
                .unwrap()
                .prepared
                .iter()
                .any(|(bytes, _)| bytes.iter().any(|&sample| sample >= 8))
            {
                break;
            }
            assert!(Instant::now() < deadline, "fresh attached PCM was not sent");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        reply.retire();
        assert!(!session.stop.load(Ordering::Acquire));
        assert_eq!(session.step(), Err(Error::Hangup));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn refused_station_ingress_retires_the_call_without_consuming_pending_pcm() {
        for classifier_refusal in [false, true] {
            check_refused_station_ingress(classifier_refusal);
        }
    }

    #[cfg(target_os = "linux")]
    fn check_refused_station_ingress(classifier_refusal: bool) {
        use crate::{
            link::{
                ring::tests::refused_tagged_phone_ingress,
                session::tests::{Input, private_phone_peer_on},
            },
            services::ProcessedPeer,
        };
        use rpt_advanced_core::{
            controller::{ControllerSettings, CourtesySettings, NodeController},
            link::{AudioPeer, LinkAudio, Mode, PhoneSource, SourcePosition},
        };

        let (io, provider) = private_phone_peer_on("1000");
        let (account, call) = io.generations();
        let source = PhoneSource::new(
            io.phone_account().unwrap().clone(),
            account,
            io.identity().call_id().unwrap(),
            call,
            1,
        )
        .unwrap();
        let activity = Arc::new(PeerSignals::for_reverse_phone(source.clone()));
        assert!(activity.authenticate_phone());
        activity.set_reverse_phone_attachment(true);
        let reply = activity.reply_target();
        let (mut session, control) = Session::new(io, reply.clone(), Instant::now(), 2).unwrap();
        let turn = |session: &mut Session| {
            // SAFETY: the fixture uniquely owns this initialized session for the entire call.
            unsafe { super::step(std::ptr::from_mut(session).cast()) }
        };

        let (incumbent, reader) = redirected_route(&activity);
        control.redirect.lock().unwrap().pending = Some(incumbent);
        provider
            .lock()
            .unwrap()
            .input
            .push_back(Input::Audio(vec![0.125; 160]));
        assert_eq!(turn(&mut session), 0);
        assert!(provider.lock().unwrap().input.is_empty());
        assert!(reader.observe().unwrap().available_samples > 0);
        assert!(reply.phone_media_allowed());

        let (mut replacement, mut reader) =
            redirected_route_with_vad(&activity, classifier_refusal);
        if classifier_refusal {
            replacement.refuse_speech_processing();
        } else {
            let (incoming, refused_reader) = refused_tagged_phone_ingress(&reply);
            replacement.incoming = incoming;
            reader = refused_reader;
        }
        let observation = replacement.incoming.observer();
        let (output, _) = LinkAudioQueue::new(960, 2).unwrap().into_endpoints();
        let slot = AudioPeer::for_phone(
            &source,
            &reply,
            Mode::phone(false),
            ProcessedPeer::new(reader),
            output,
            960,
        )
        .unwrap();
        let (mut graph, _) = LinkAudio::new(vec![slot], 960).unwrap();
        let (mut controller, _) = NodeController::new(
            ControllerSettings {
                hang_ms: 0,
                ..Default::default()
            },
            Vec::new(),
            Vec::new(),
            CourtesySettings::default(),
        )
        .unwrap();
        control.redirect.lock().unwrap().pending = Some(replacement);
        {
            let mut provider = provider.lock().unwrap();
            provider.retry_blocked_timed_audio = true;
            provider
                .input
                .extend([Input::Audio(vec![0.25; 160]), Input::Audio(vec![0.5; 160])]);
        }

        assert_eq!(turn(&mut session), -1);
        assert!(reply.ended());
        assert!(session.stop.load(Ordering::Acquire));
        assert_eq!(turn(&mut session), -1);
        {
            let owner = provider.lock().unwrap();
            // Both offers of the refused span retain its exact source position.
            assert_eq!(owner.source_credits, [(0, 160), (160, 0), (160, 0)]);
            assert_eq!(owner.input.len(), 2);
            for (input, marker) in owner.input.iter().zip([0.25, 0.5]) {
                assert!(matches!(input, Input::Audio(pcm) if pcm.len() == 160
                        && pcm.iter().all(|&sample| sample == marker)));
            }
            assert!(owner.prepared.is_empty());
        }

        // The classifier refused after the ring accepted PCM. A ring refusal
        // never accepted the same frame. Neither error can deliver it to RF.
        assert_eq!(
            observation.observe().unwrap().available_samples,
            if classifier_refusal { 160 } else { 0 }
        );
        let mut audio = [1.0; 960];
        assert!(
            !graph
                .process(
                    &mut controller,
                    false,
                    &mut audio,
                    SourcePosition::default()
                )
                .unwrap()
        );
        assert_eq!(audio, [0.0; 960]);
        assert_eq!(graph.active_count(), 0);
        drop(session);
        assert_eq!(provider.lock().unwrap().drops, 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_and_expired_login_output_cannot_start_the_field_timer() {
        use crate::{link::session::tests::private_phone_peer_on, phone::PhoneCalls};
        use rpt_advanced_core::{
            audio::{PcmRead, PcmStreamReader},
            messages::PhoneAuthenticationPrompt::Login,
        };
        use std::{thread, time::Duration};

        struct Clip {
            sample: Option<f32>,
            fails_after_audio: bool,
        }
        impl PcmStreamReader for Clip {
            fn render(&mut self, output: &mut [f32]) -> PcmRead {
                let Some(sample) = self.sample.take() else {
                    return PcmRead::Failed;
                };
                output.fill(sample);
                if self.fails_after_audio {
                    PcmRead::Samples(output.len())
                } else {
                    PcmRead::FinalSamples(output.len())
                }
            }
        }

        let _serial = crate::fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (io, provider) = private_phone_peer_on("1000");
        let mut calls = PhoneCalls::new(1, 2).unwrap();
        let source = calls.admit(io, 0).unwrap();
        let reply = calls.reply(&source).unwrap();
        let mut transport = calls.fixture_reply_queue(&source, &reply).unwrap();
        let queue = |calls: &mut PhoneCalls, sample, fails_after_audio| {
            calls
                .queue_login_prompt(
                    &source,
                    &reply,
                    Box::new(Clip {
                        sample: Some(sample),
                        fails_after_audio,
                    }),
                    Login,
                )
                .unwrap();
        };
        let drain = |transport: &mut FixtureReplies| {
            let limit = Instant::now() + Duration::from_secs(2);
            loop {
                transport.0.step().unwrap();
                if transport.0.current.is_none() {
                    break;
                }
                assert!(Instant::now() < limit, "private prompt did not finish");
                thread::sleep(Duration::from_millis(1));
            }
        };

        // Even when some PCM was sent, a failed source never starts the timer.
        queue(&mut calls, 0.25, true);
        drain(&mut transport);
        assert_eq!(transport.0.outbound.private_losses(), 0);
        let first_packets = provider.lock().unwrap().prepared.len();
        assert!(first_packets > 0);
        assert!(calls.expired_login_fields(50_000, |_| Some(10)).is_empty());

        // The provider retains no accepted packet while returning WouldBlock.
        provider.lock().unwrap().prepared_result = 1;
        queue(&mut calls, 0.5, false);
        transport.0.step().unwrap();
        let packet = {
            let provider = provider.lock().unwrap();
            assert_eq!(provider.prepared.len(), first_packets + 1);
            provider.prepared[first_packets].clone()
        };
        assert!(!packet.0.is_empty());
        let due = transport.0.next_ns;
        let limit = Instant::now() + Duration::from_millis(100);
        while transport.0.io.private_now().unwrap() < due {
            assert!(
                Instant::now() < limit,
                "pending prompt missed its next cadence"
            );
            thread::sleep(Duration::from_millis(1));
        }
        transport.0.step().unwrap();
        provider.lock().unwrap().prepared_result = 2; // Native packet expired.
        drain(&mut transport);
        assert_eq!(transport.0.outbound.private_losses(), 1);
        assert_eq!(
            provider.lock().unwrap().prepared[first_packets..],
            [packet.clone(), packet.clone(), packet]
        );
        assert!(calls.expired_login_fields(50_000, |_| Some(10)).is_empty());
        assert!(!reply.ended());

        provider.lock().unwrap().prepared_result = 0;
        queue(&mut calls, 0.75, false);
        drain(&mut transport);
        let expired = calls.expired_login_fields(50_000, |_| Some(10));
        assert_eq!(expired, [(source, reply)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn outgoing_station_audio_starts_after_the_silence_already_sent_on_the_call() {
        station_audio_after_silence(0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_terminal_provider_write_retires_the_outgoing_call_without_replaying_station_audio() {
        station_audio_after_silence(-1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_outgoing_call_leaves_new_station_audio_queued_during_native_backpressure() {
        station_audio_after_silence(1);
    }

    #[cfg(target_os = "linux")]
    fn station_audio_after_silence(send_result: i32) {
        use crate::link::session::tests::private_phone_peer_on;
        use rpt_advanced_core::link::PhoneSource;

        let (io, provider) = private_phone_peer_on("1000");
        let rate = io.rate();
        let (account, call) = io.generations();
        let source = PhoneSource::new(
            io.phone_account().unwrap().clone(),
            account,
            io.identity().call_id().unwrap(),
            call,
            1,
        )
        .unwrap();
        let activity = Arc::new(PeerSignals::for_outgoing_phone(source));
        let epoch = Instant::now();
        let (mut session, control) = Session::new(io, activity.reply_target(), epoch, 2).unwrap();
        let (mut route, _reader) = redirected_route(&activity);
        let clock = Arc::new(SourceClock::new(epoch));
        clock.restart();
        clock.advance(0);
        clock.observe();
        let stamp = clock.advance(GENERATED_FRAMES);
        assert!(stamp.born_ns.is_some());
        route.bind(clock);
        let (mut station, queue) = LinkAudioQueue::new(GENERATED_FRAMES, 1)
            .unwrap()
            .into_endpoints();
        route.outgoing = queue;
        let span = AudioSpan {
            stream: stamp.stream,
            source_start: stamp.sample,
            born_ns: stamp.born_ns,
            ..AudioSpan::default()
        };
        assert_eq!(station.write(span, &[0.25; GENERATED_FRAMES]), 0);

        // The first turn has no installed station route and sends a silent packet.
        session.step().unwrap();
        let expected_start = {
            let state = provider.lock().unwrap();
            assert_eq!(state.prepared.len(), 1);
            let (silence, timestamp) = &state.prepared[0];
            assert!(!silence.is_empty() && silence.iter().all(|&sample| sample == 0));
            let duration_ms = state.prepared_frames[0] * 1000 / rate;
            assert!(duration_ms > 0);
            timestamp.wrapping_add(duration_ms)
        };

        // The newly installed route already has audio born during the silent interval.
        control.redirect.lock().unwrap().pending = Some(route);
        provider.lock().unwrap().prepared_result = send_result;
        let turn = |owner: &mut Session| {
            // SAFETY: this synchronous fixture exclusively owns the live callback context.
            unsafe { super::step(std::ptr::from_mut(owner).cast()) }
        };
        let terminal = send_result < 0;
        assert_eq!(turn(&mut session), if terminal { -1 } else { 0 });
        let state = provider.lock().unwrap();
        assert_eq!(state.prepared.len(), 2);
        let (audio, timestamp) = &state.prepared[1];
        assert!(audio.iter().any(|&sample| sample >= 8));
        assert_eq!(*timestamp, expected_start);
        let blocked = (send_result == 1).then(|| state.prepared[1].clone());
        drop(state);
        assert_eq!(activity.ended(), terminal);
        assert_eq!(session.stop.load(Ordering::Acquire), terminal);

        if let Some(blocked) = blocked {
            let following = AudioSpan {
                source_start: span.source_start + GENERATED_FRAMES as u64,
                born_ns: span.born_ns.map(|born| born + GENERATED_NS),
                ..span
            };
            assert_eq!(station.write(following, &[-0.25; GENERATED_FRAMES]), 0);
            let waiting_span = |session: &mut Session| {
                let next = session
                    .radio
                    .as_mut()
                    .unwrap()
                    .outgoing
                    .peek_span()
                    .unwrap();
                assert_eq!(next.span, following);
                assert_eq!(next.frames, GENERATED_FRAMES);
            };

            assert_eq!(turn(&mut session), 0);
            {
                let mut state = provider.lock().unwrap();
                assert_eq!(state.prepared.len(), 3);
                assert_eq!(state.prepared[2], blocked);
                state.prepared_result = 0;
            }
            waiting_span(&mut session);

            assert_eq!(turn(&mut session), 0);
            let state = provider.lock().unwrap();
            assert_eq!(state.prepared.len(), 4);
            assert_eq!(state.prepared[3], blocked);
            drop(state);
            waiting_span(&mut session);
            assert!(session.outbound.ready_for_private_input());
            assert!(!activity.ended());
        }

        if terminal {
            provider.lock().unwrap().prepared_result = 0;
            assert_eq!(turn(&mut session), -1);
            assert_eq!(provider.lock().unwrap().prepared.len(), 2);
            drop(session);
            assert_eq!(provider.lock().unwrap().drops, 1);
        }
    }

    #[test]
    fn a_poisoned_redirect_is_a_terminal_handoff_error() {
        let slot = Mutex::new(RedirectSlot::default());
        let abandoned = std::panic::catch_unwind(|| {
            let _held = slot.lock().unwrap();
            panic!("handoff owner stopped before releasing the slot");
        });
        assert!(abandoned.is_err());
        assert!(matches!(
            RedirectSlot::take_next(&slot),
            Err(Error::Operation)
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn full_generated_audio_queue_preserves_the_first_buffer() {
        use crate::link::session::tests::private_phone_peer_on;
        use rpt_advanced_core::link::PhoneSource;

        let (io, provider) = private_phone_peer_on("1000");
        let (account, call) = io.generations();
        let source = PhoneSource::new(
            io.phone_account().unwrap().clone(),
            account,
            io.identity().call_id().unwrap(),
            call,
            1,
        )
        .unwrap();
        let activity = PeerSignals::for_reverse_phone(source);
        let (mut session, _control) =
            Session::new(io, activity.reply_target(), Instant::now(), 2).unwrap();
        let now = session.io.private_now().unwrap();
        session.samples.fill(0.25);
        session.queue_generated(now, GENERATED_FRAMES).unwrap();
        session.samples.fill(-0.25);
        assert_eq!(
            session.queue_generated(now + GENERATED_NS, GENERATED_FRAMES),
            Err(Error::Write)
        );
        assert_eq!(session.output.dropped_samples(), GENERATED_FRAMES as u64);

        session.step().unwrap();
        let provider = provider.lock().unwrap();
        assert_eq!(provider.prepared.len(), 1);
        assert!(provider.prepared[0].0.iter().any(|&sample| sample >= 8));
    }

    #[test]
    fn retains_the_birth_of_station_audio_read_ahead_of_its_clock() {
        let clock = SourceClock::new(Instant::now());
        clock.restart();
        // Install a real mapping for a previous 10 ms output callback.
        assert!(clock.advance(480).born_ns.is_none());
        clock.observe();

        let (mut producer, mut consumer) = LinkAudioQueue::new(1920, 2).unwrap().into_endpoints();
        let mut buffer = [0.0; GENERATED_FRAMES];
        let stamp = clock.advance(480);
        let first_birth = stamp.born_ns.unwrap();
        let span = AudioSpan {
            stream: stamp.stream,
            source_start: stamp.sample,
            born_ns: stamp.born_ns,
            ..AudioSpan::default()
        };
        assert_eq!(producer.write(span, &[0.25; 480]), 0);
        let first = consumer.read_span(&mut buffer).unwrap();
        let first_call_birth =
            station_birth(first.span.born_ns, first_birth - 1_000_000, 10_000_000_000);

        // A variable-size 40 ms callback is consumed in two 20 ms pieces.
        let stamp = clock.advance(1920);
        let second_birth = stamp.born_ns.unwrap();
        let span = AudioSpan {
            stream: stamp.stream,
            source_start: stamp.sample,
            born_ns: stamp.born_ns,
            ..AudioSpan::default()
        };
        assert_eq!(producer.write(span, &[0.5; 1920]), 0);
        let prefix = consumer.read_span(&mut buffer).unwrap();
        let suffix = consumer.read_span(&mut buffer).unwrap();
        assert_eq!(
            prefix.span.source_start,
            first.span.source_start + first.frames as u64
        );
        assert_eq!(
            suffix.span.source_start,
            prefix.span.source_start + prefix.frames as u64
        );
        let host_now = second_birth + 1_000_000;
        let call_now = 10_011_000_000;
        let prefix_call_birth = station_birth(prefix.span.born_ns, host_now, call_now);
        let suffix_call_birth = station_birth(suffix.span.born_ns, host_now, call_now);
        assert_eq!(
            (first_call_birth, prefix_call_birth, suffix_call_birth),
            (
                Some(10_001_000_000),
                Some(10_010_000_000),
                Some(10_030_000_000)
            ),
            "the call owner needs original births for both elapsed and upcoming station audio"
        );
        assert_eq!(station_birth(None, host_now, call_now), None);
        assert_eq!(station_birth(Some(1), 3, 1), None);
        assert_eq!(station_birth(Some(3), 1, u64::MAX), None);
    }
}

//! One station thread advances each active media source by a bounded turn.

use super::finite::{FiniteWriter, PrefixState, SegmentConsumer, SegmentProgress};
#[cfg(test)]
use super::{Context, ProviderStream, StreamStep};
#[cfg(test)]
use crate::abi as ffi;
use crate::link::ring::{InboundConsumer, InboundPolicy, InboundProducer, InboundRing};
use rpt_advanced_core::{
    audio::{MorseRenderer, MorseSwitch, PcmRead, PcmStreamReader, ToneSequence},
    media::{MediaError, MediaProgram, MediaSource, PreparedAudio, StationMediaSession},
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    collections::VecDeque,
    ffi::CString,
    future::{Future, poll_fn},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Poll, Waker},
    thread::{self, JoinHandle},
    time::Duration,
};
#[cfg(test)]
use std::{ffi::c_void, ptr};

#[cfg(target_os = "linux")]
#[path = "ordinary.rs"]
mod ordinary;

#[cfg(any(test, target_os = "linux"))]
#[path = "lifecycle.rs"]
mod lifecycle;
#[cfg(any(test, target_os = "linux"))]
pub(super) use lifecycle::Lifecycle;

// Targets without the Linux transport still schedule local tone, Morse
// and prepared PCM. They have no file-opening or retirement queue.
#[cfg(not(any(test, target_os = "linux")))]
pub(super) struct Lifecycle {
    activity: Arc<super::prewarm::Activity>,
}

#[cfg(not(any(test, target_os = "linux")))]
impl Lifecycle {
    pub(super) fn with_activity(
        activity: Arc<super::prewarm::Activity>,
    ) -> Result<Self, MediaError> {
        Ok(Self { activity })
    }
}

const STREAM_CHUNK: usize = 4096;
const PERIOD: usize = rpt_advanced_core::NATIVE_SAMPLE_RATE_HZ as usize / 50;

#[derive(Default)]
struct JobControl {
    requested: AtomicU64,
    cancelled: AtomicU64,
    completed: AtomicU64,
    failed: AtomicU64,
    fallback_morse: AtomicU64,
    consumer_outstanding: AtomicUsize,
    abandoned: AtomicBool,
    registration_failed: AtomicBool,
}

impl JobControl {
    fn is_cancelled(&self, stopping: &AtomicBool, generation: u64) -> bool {
        stopping.load(Ordering::Acquire)
            || self.requested.load(Ordering::Acquire) != generation
            || self.cancelled.load(Ordering::Acquire) == generation
    }
}

struct WorkerJob {
    source: WorkerSource,
    control: Arc<JobControl>,
    ready: Producer<(u64, u64, SegmentConsumer)>,
    retired: Consumer<(u64, SegmentConsumer)>,
    handled: u64,
    one_shot: bool,
}

enum WorkerSource {
    Program(MediaProgram),
    Prepared(PreparedAudio),
}

/// Callback-side handle; endpoint transfer prevents ring destruction on audio.
struct StreamReader {
    control: Arc<JobControl>,
    ready: Consumer<(u64, u64, SegmentConsumer)>,
    retired: Producer<(u64, SegmentConsumer)>,
    generation: u64,
    delay_remaining: u64,
    consumer: Option<(u64, SegmentConsumer)>,
    morse_available: bool,
    fallback_morse_pending: bool,
}

impl StreamReader {
    fn retire_consumer(&mut self) -> bool {
        let Some((generation, consumer)) = self.consumer.take() else {
            return true;
        };
        match self.retired.push((generation, consumer)) {
            Ok(()) => true,
            Err(rtrb::PushError::Full((generation, consumer))) => {
                self.consumer = Some((generation, consumer));
                false
            }
        }
    }

    fn retire_available(&mut self) {
        if !self.retire_consumer() {
            return;
        }
        while let Ok((generation, _, consumer)) = self.ready.pop() {
            if let Err(rtrb::PushError::Full((generation, consumer))) =
                self.retired.push((generation, consumer))
            {
                self.consumer = Some((generation, consumer));
                return;
            }
        }
    }

    fn acquire_consumer(&mut self) {
        if self.consumer.is_some() {
            return;
        }
        while let Ok((generation, delay, consumer)) = self.ready.pop() {
            if generation == self.generation {
                self.delay_remaining = delay;
                self.consumer = Some((generation, consumer));
                return;
            }
            if let Err(rtrb::PushError::Full((generation, consumer))) =
                self.retired.push((generation, consumer))
            {
                self.consumer = Some((generation, consumer));
                return;
            }
        }
    }
    fn finish_read(&mut self, produced: usize) -> PcmRead {
        let failed = self.control.failed.load(Ordering::Acquire) == self.generation;
        if produced != 0 {
            // Preserve valid partial PCM, but never acknowledge a failed stream as EOF.
            if failed {
                PcmRead::Samples(produced)
            } else {
                PcmRead::FinalSamples(produced)
            }
        } else if !self.retire_consumer() {
            PcmRead::Pending
        } else if failed {
            PcmRead::Failed
        } else {
            PcmRead::Finished
        }
    }
}

impl PcmStreamReader for StreamReader {
    fn start(&mut self) {
        let next = self.generation.wrapping_add(1).max(1);
        self.generation = next;
        self.delay_remaining = 0;
        self.control.fallback_morse.store(
            if self.fallback_morse_pending { next } else { 0 },
            Ordering::Relaxed,
        );
        self.fallback_morse_pending = false;
        self.control.requested.store(next, Ordering::Release);
    }

    fn defer_before_output(&mut self) -> bool {
        // Zero suspends production without cancelling the restartable recipe.
        // Playback must call start before it reads this deferred attempt again.
        self.control.requested.store(0, Ordering::Release);
        self.retire_available();
        true
    }

    fn render(&mut self, output: &mut [f32]) -> PcmRead {
        if self.control.registration_failed.load(Ordering::Acquire) {
            return PcmRead::Failed;
        }
        if output.is_empty() || self.generation == 0 {
            return PcmRead::Pending;
        }
        if self.control.cancelled.load(Ordering::Acquire) == self.generation {
            self.retire_consumer();
            return PcmRead::Pending;
        }
        let mut produced = 0;
        while produced < output.len() {
            // Completion is published after the last endpoint. Acquire it before
            // checking ready, so a completed program cannot hide its last segment.
            let completed = self.control.completed.load(Ordering::Acquire) == self.generation
                || self.control.failed.load(Ordering::Acquire) == self.generation;
            self.acquire_consumer();
            if self
                .consumer
                .as_ref()
                .is_some_and(|(generation, _)| *generation != self.generation)
            {
                self.retire_consumer();
                return if produced == 0 {
                    PcmRead::Pending
                } else {
                    PcmRead::Samples(produced)
                };
            }
            let Some((_, consumer)) = self.consumer.as_mut() else {
                return if completed {
                    self.finish_read(produced)
                } else if produced == 0 {
                    PcmRead::Pending
                } else {
                    PcmRead::Samples(produced)
                };
            };
            if consumer.finished(completed) {
                if !self.retire_consumer() {
                    return if produced == 0 {
                        PcmRead::Pending
                    } else {
                        PcmRead::Samples(produced)
                    };
                }
                continue;
            }
            // A short real prefix can finish the segment, supply just the
            // converter delay, or leave a temporarily empty producer. Only
            // another positive read may advance the station output cursor.
            let width = (output.len() - produced).min(PERIOD);
            let tail = &mut output[produced..produced + width];
            let (count, state) = consumer.render_prefix(tail);
            let skip = self.delay_remaining.min(count as u64) as usize;
            self.delay_remaining -= skip as u64;
            if skip != 0 {
                tail.copy_within(skip..count, 0);
                tail[count - skip..count].fill(0.0);
            }
            produced += count - skip;
            if state == PrefixState::Failed {
                self.control
                    .failed
                    .store(self.generation, Ordering::Release);
                return self.finish_read(produced);
            }
            if state == PrefixState::Pending {
                return if produced == 0 {
                    PcmRead::Pending
                } else {
                    PcmRead::Samples(produced)
                };
            }
        }
        PcmRead::Samples(produced)
    }

    fn cancel(&mut self) {
        if self.generation == 0 {
            self.control.abandoned.store(true, Ordering::Release);
            return;
        }
        self.control
            .cancelled
            .store(self.generation, Ordering::Release);
        if self.control.requested.load(Ordering::Acquire) == 0 {
            // Terminal cancellation of a held recipe must permit one-shot reclamation.
            self.control
                .requested
                .store(self.generation, Ordering::Release);
        }
        self.retire_available();
    }

    fn select_morse_fallback(&mut self) -> MorseSwitch {
        if !self.morse_available {
            return MorseSwitch::Unavailable;
        }
        if self.generation == 0 {
            self.fallback_morse_pending = true;
            return MorseSwitch::Selected;
        }
        if self.control.fallback_morse.load(Ordering::Acquire) != self.generation {
            let next = self.generation.wrapping_add(1).max(1);
            self.generation = next;
            self.delay_remaining = 0;
            // Replacement invalidates the old producer without terminating this job.
            // Publish before retirement; retries must keep the same Morse generation.
            self.control.fallback_morse.store(next, Ordering::Relaxed);
            self.control.requested.store(next, Ordering::Release);
        }
        if self
            .consumer
            .as_ref()
            .is_some_and(|(generation, _)| *generation != self.generation)
            && !self.retire_consumer()
        {
            return MorseSwitch::Pending;
        }
        self.acquire_consumer();
        if self
            .consumer
            .as_ref()
            .is_some_and(|(generation, _)| *generation != self.generation)
        {
            MorseSwitch::Pending
        } else {
            MorseSwitch::Selected
        }
    }
}

impl Drop for StreamReader {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Configuration-time builder retained by the runtime generation on its control owner.
pub(super) struct StationSession {
    node: String,
    generation: u64,
    #[cfg(test)]
    file: Arc<Context>,
    #[cfg(test)]
    speech: Arc<Context>,
    jobs: Vec<WorkerJob>,
    requests: Inbox,
    lifecycle: Arc<Lifecycle>,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    _ordinary_authority: Option<rpt_advanced_core::runtime::OrdinaryMediaAuthority>,
    #[cfg(target_os = "linux")]
    ordinary: Option<Arc<ordinary::Route>>,
}

impl StationSession {
    #[cfg(test)]
    pub(super) fn new(
        node: String,
        generation: u64,
        file: Arc<Context>,
        speech: Arc<Context>,
    ) -> Result<Self, MediaError> {
        Self::with_lifecycle(node, generation, file, speech, Arc::new(Lifecycle::new()?))
    }

    pub(super) fn with_lifecycle(
        node: String,
        generation: u64,
        #[cfg(test)] file: Arc<Context>,
        #[cfg(test)] speech: Arc<Context>,
        lifecycle: Arc<Lifecycle>,
    ) -> Result<Self, MediaError> {
        if node.is_empty() || generation == 0 {
            return Err(MediaError::InvalidRequest);
        }
        Ok(Self {
            node,
            generation,
            #[cfg(test)]
            file,
            #[cfg(test)]
            speech,
            jobs: Vec::new(),
            requests: Inbox::default(),
            lifecycle,
            stopping: Arc::new(AtomicBool::new(false)),
            worker: None,
            _ordinary_authority: None,
            #[cfg(target_os = "linux")]
            ordinary: None,
        })
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn with_ordinary_file_peer(mut self, peer: Option<super::OrdinaryFilePeer>) -> Self {
        if let Some(route) = self.ordinary.as_mut() {
            Arc::get_mut(route)
                .expect("unshared route at setup")
                .set_peer(peer);
        }
        self
    }

    pub(super) fn with_ordinary_authority(
        mut self,
        authority: Option<rpt_advanced_core::runtime::OrdinaryMediaAuthority>,
        _timeout_ms: u32,
        #[cfg(target_os = "linux")] speech: super::speech_control::Client,
    ) -> Self {
        #[cfg(target_os = "linux")]
        {
            self.ordinary = authority
                .as_ref()
                .map(|owner| Arc::new(ordinary::Route::new(owner.clone(), _timeout_ms, speech)));
        }
        self._ordinary_authority = authority;
        self
    }
}

impl StationMediaSession for StationSession {
    fn register_program(
        &mut self,
        program: MediaProgram,
        one_shot: bool,
    ) -> Result<Box<dyn PcmStreamReader>, MediaError> {
        self.register_source(program, one_shot)
    }

    fn register_prepared(
        &mut self,
        audio: PreparedAudio,
    ) -> Result<Box<dyn PcmStreamReader>, MediaError> {
        if self.worker.is_none()
            || self.stopping.load(Ordering::Acquire)
            || !(8_000..=192_000).contains(&audio.sample_rate_hz())
        {
            return Err(MediaError::InvalidRequest);
        }
        let (ready, reader_ready) = RingBuffer::new(1);
        let (reader_retired, retired) = RingBuffer::new(1);
        let control = Arc::new(JobControl::default());
        self.requests.push(WorkerJob {
            source: WorkerSource::Prepared(audio),
            control: Arc::clone(&control),
            ready,
            retired,
            handled: 0,
            one_shot: true,
        })?;
        Ok(Box::new(StreamReader {
            control,
            ready: reader_ready,
            retired: reader_retired,
            generation: 0,
            delay_remaining: 0,
            consumer: None,
            morse_available: false,
            fallback_morse_pending: false,
        }))
    }

    fn start(&mut self) -> Result<(), MediaError> {
        if self.worker.is_some() {
            return Err(MediaError::InvalidRequest);
        }
        let requests = self.requests.clone();
        let lifecycle = Arc::clone(&self.lifecycle);
        #[cfg(test)]
        let file = Arc::clone(&self.file);
        #[cfg(test)]
        let speech = Arc::clone(&self.speech);
        let stopping = Arc::clone(&self.stopping);
        #[cfg(target_os = "linux")]
        let ordinary = self.ordinary.clone();
        #[cfg(target_os = "linux")]
        let reactor = ordinary
            .as_ref()
            .map(|_| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .max_blocking_threads(2)
                    .build()
            })
            .transpose()
            .map_err(|_| MediaError::Io)?;
        let jobs = std::mem::take(&mut self.jobs);
        let name = format!("rptadv-media-{}-{}", self.node, self.generation);
        self.worker = Some(
            thread::Builder::new()
                .name(name)
                .spawn(move || {
                    schedule(
                        jobs,
                        requests,
                        #[cfg(test)]
                        (file, speech),
                        stopping,
                        lifecycle,
                        #[cfg(target_os = "linux")]
                        ordinary,
                        #[cfg(target_os = "linux")]
                        reactor,
                    )
                })
                .map_err(|_| MediaError::Io)?,
        );
        Ok(())
    }
}

impl StationSession {
    fn register_source(
        &mut self,
        program: MediaProgram,
        one_shot: bool,
    ) -> Result<Box<dyn PcmStreamReader>, MediaError> {
        if self.stopping.load(Ordering::Acquire) || program.primary.is_empty() {
            return Err(MediaError::InvalidRequest);
        }
        for source in &program.primary {
            validate_source(source)?;
        }
        for morse in &program.morse {
            MorseRenderer::new(
                &morse.text,
                morse.speed_wpm,
                morse.frequency_hz,
                morse.level_db,
            )
            .map_err(|_| MediaError::InvalidRequest)?;
        }
        let (ready, reader_ready) = RingBuffer::new(1);
        let (reader_retired, retired) = RingBuffer::new(1);
        let control = Arc::new(JobControl::default());
        let morse_available = !program.morse.is_empty();
        let job = WorkerJob {
            source: WorkerSource::Program(program),
            control: Arc::clone(&control),
            ready,
            retired,
            handled: 0,
            one_shot,
        };
        if one_shot {
            self.requests.push(job)?;
        } else if self.worker.is_some() {
            return Err(MediaError::InvalidRequest);
        } else {
            self.jobs.try_reserve(1).map_err(|_| MediaError::Io)?;
            self.jobs.push(job);
        }
        Ok(Box::new(StreamReader {
            control,
            ready: reader_ready,
            retired: reader_retired,
            generation: 0,
            delay_remaining: 0,
            consumer: None,
            morse_available,
            fallback_morse_pending: false,
        }))
    }
}

impl Drop for StationSession {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
impl super::NativeMediaPreparer {
    /// Size of the initial one-shot inbox reservation for allocation-fault tests.
    pub(crate) fn first_notice_reservation_bytes() -> usize {
        let mut jobs = VecDeque::<WorkerJob>::new();
        jobs.try_reserve(1).unwrap();
        jobs.capacity() * std::mem::size_of::<WorkerJob>()
    }
}

#[derive(Clone, Default)]
struct Inbox(Arc<Mutex<VecDeque<WorkerJob>>>);
impl Inbox {
    fn push(&self, job: WorkerJob) -> Result<(), MediaError> {
        let mut q = self.0.lock().unwrap();
        q.try_reserve(1).map_err(|_| MediaError::Io)?;
        q.push_back(job);
        Ok(())
    }
    fn pop(&self) -> Option<WorkerJob> {
        self.0.lock().unwrap().pop_front()
    }
}

type Running = Pin<Box<dyn Future<Output = WorkerJob>>>;
enum Slot {
    Idle(WorkerJob),
    Running(Running),
}

async fn yield_visit() {
    let mut yielded = false;
    poll_fn(|_| {
        if std::mem::replace(&mut yielded, true) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await
}

fn schedule(
    initial: Vec<WorkerJob>,
    requests: Inbox,
    #[cfg(test)] (file, speech): (Arc<Context>, Arc<Context>),
    stopping: Arc<AtomicBool>,
    lifecycle: Arc<Lifecycle>,
    #[cfg(target_os = "linux")] ordinary: Option<Arc<ordinary::Route>>,
    #[cfg(target_os = "linux")] reactor: Option<tokio::runtime::Runtime>,
) {
    #[cfg(target_os = "linux")]
    let _entered = reactor.as_ref().map(tokio::runtime::Runtime::enter);
    let mut jobs: Vec<Option<Slot>> = initial
        .into_iter()
        .map(|job| Some(Slot::Idle(job)))
        .collect();
    let mut cx = std::task::Context::from_waker(Waker::noop());
    while !stopping.load(Ordering::Acquire) {
        if let Some(incoming) = requests.pop() {
            if jobs.try_reserve(1).is_ok() {
                jobs.push(Some(Slot::Idle(incoming)));
            } else {
                incoming
                    .control
                    .registration_failed
                    .store(true, Ordering::Release);
                let generation = incoming.control.requested.load(Ordering::Acquire);
                if generation != 0 {
                    fail(&incoming.control, generation);
                }
            }
        }
        jobs.retain_mut(|slot| {
            let next = match slot.take().unwrap() {
                Slot::Idle(mut job) => {
                    reclaim(&job.control, &mut job.retired);
                    if one_shot_done(&job) {
                        return false;
                    }
                    let generation = job.control.requested.load(Ordering::Acquire);
                    if generation != 0
                        && generation != job.handled
                        && job.control.consumer_outstanding.load(Ordering::Acquire) == 0
                    {
                        job.handled = generation;
                        let (stop, life) = (stopping.clone(), lifecycle.clone());
                        #[cfg(test)]
                        let (file, speech) = (file.clone(), speech.clone());
                        #[cfg(target_os = "linux")]
                        let ordinary = ordinary.clone();
                        Slot::Running(Box::pin(async move {
                            let _foreground = life.activity.begin();
                            produce(
                                &mut job,
                                generation,
                                #[cfg(test)]
                                (&file, &speech),
                                &stop,
                                #[cfg(any(test, target_os = "linux"))]
                                &life,
                                InboundRing::open,
                                #[cfg(target_os = "linux")]
                                ordinary.as_ref(),
                            )
                            .await;
                            job
                        }))
                    } else {
                        Slot::Idle(job)
                    }
                }
                Slot::Running(mut run) => match run.as_mut().poll(&mut cx) {
                    Poll::Pending => Slot::Running(run),
                    Poll::Ready(job) => Slot::Idle(job),
                },
            };
            *slot = Some(next);
            true
        });
        #[cfg(target_os = "linux")]
        if let Some(reactor) = &reactor {
            reactor.block_on(async { tokio::time::sleep(Duration::from_millis(1)).await });
            continue;
        }
        thread::sleep(Duration::from_millis(1));
    }
    drop(jobs);
    #[cfg(any(test, target_os = "linux"))]
    lifecycle.drain_station(&stopping);
}

struct Cancellation<'a> {
    control: &'a JobControl,
    stopping: &'a AtomicBool,
    generation: u64,
}

#[cfg(test)]
unsafe extern "C" fn is_cancelled(context: *const c_void) -> u32 {
    // SAFETY: raw_cancellation is used only during synchronous provider calls.
    let cancellation = unsafe { &*context.cast::<Cancellation<'_>>() };
    u32::from(
        cancellation
            .control
            .is_cancelled(cancellation.stopping, cancellation.generation),
    )
}

#[cfg(test)]
fn raw_cancellation(cancellation: &Cancellation<'_>) -> ffi::rptadv_media_cancellation {
    ffi::rptadv_media_cancellation {
        context: ptr::from_ref(cancellation).cast(),
        is_cancelled: Some(is_cancelled),
    }
}

#[cfg(target_os = "linux")]
enum Admission {
    Speech(super::speech_control::Permit),
    Upload(Arc<ordinary::Route>),
}

enum WorkerStream {
    #[cfg(test)]
    Provider(lifecycle::Ticket, f32),
    #[cfg(target_os = "linux")]
    Ordinary(ordinary::Stream, f32),
    Prepared(
        PreparedAudio,
        usize,
        #[cfg(target_os = "linux")] Option<Admission>,
    ),
    Tone(ToneSequence),
    Morse(MorseRenderer),
}
impl WorkerStream {
    fn rate(&self) -> u32 {
        match self {
            #[cfg(test)]
            Self::Provider(ticket, _) => match ticket.stream.as_ref().unwrap() {
                lifecycle::Opened::Provider(stream) => {
                    stream.rate.expect("real samples follow format")
                }
                lifecycle::Opened::Speech(speech) => speech.sample_rate_hz(),
                #[cfg(target_os = "linux")]
                lifecycle::Opened::OrdinaryFile(..) => unreachable!("file ticket handed off"),
            },
            #[cfg(target_os = "linux")]
            Self::Ordinary(stream, _) => stream.rate(),
            Self::Prepared(clip, ..) => clip.sample_rate_hz(),
            _ => 48000,
        }
    }
    async fn read(
        &mut self,
        out: &mut [f32],
        cancel: &Cancellation<'_>,
    ) -> Result<usize, MediaError> {
        #[cfg(not(any(test, target_os = "linux")))]
        if cancel
            .control
            .is_cancelled(cancel.stopping, cancel.generation)
        {
            return Err(MediaError::Cancelled);
        }
        match self {
            #[cfg(test)]
            Self::Provider(ticket, gain) => loop {
                if cancel
                    .control
                    .is_cancelled(cancel.stopping, cancel.generation)
                {
                    return Err(MediaError::Cancelled);
                }
                if ticket.stream.is_none() && !ticket.take_ready()? {
                    yield_visit().await;
                    continue;
                }
                let event = match ticket.stream.as_mut().unwrap() {
                    lifecycle::Opened::Provider(stream) => {
                        stream.step(out, &raw_cancellation(cancel))?
                    }
                    lifecycle::Opened::Speech(speech) => speech.step(out),
                    #[cfg(target_os = "linux")]
                    lifecycle::Opened::OrdinaryFile(..) => return Err(MediaError::Io),
                };
                match event {
                    StreamStep::Pending => yield_visit().await,
                    StreamStep::Eof => return Ok(0),
                    StreamStep::Samples(n) => {
                        for sample in &mut out[..n] {
                            *sample *= *gain;
                        }
                        return Ok(n);
                    }
                }
            },
            #[cfg(target_os = "linux")]
            Self::Ordinary(stream, gain) => {
                let out = <&mut [f32; STREAM_CHUNK]>::try_from(out)
                    .map_err(|_| MediaError::InvalidRequest)?;
                let count = stream.read(out, cancel).await?;
                for sample in &mut out[..count] {
                    *sample *= *gain;
                }
                Ok(count)
            }
            Self::Prepared(clip, pos, ..) => {
                let n = out.len().min(clip.samples().len().saturating_sub(*pos));
                out[..n].copy_from_slice(&clip.samples()[*pos..*pos + n]);
                *pos += n;
                Ok(n)
            }
            Self::Tone(tone) => Ok(tone.render(out)),
            Self::Morse(morse) => Ok(morse.render(out)),
        }
    }
}

/// Check every alternative on control, before audio can request the program.
fn validate_source(source: &MediaSource) -> Result<(), MediaError> {
    if !source.has_file()
        && source.speech.is_none()
        && source.tone.is_none()
        && source.morse.is_none()
    {
        return Err(MediaError::InvalidRequest);
    }
    if source
        .file
        .as_deref()
        .is_some_and(|path| CString::new(path.as_os_str().as_encoded_bytes()).is_err())
        || source.speech.as_ref().is_some_and(|speech| {
            CString::new(speech.text.as_bytes()).is_err()
                || CString::new(speech.model.as_os_str().as_encoded_bytes()).is_err()
                || !(1..=1000).contains(&speech.speed_percent)
                || !(-60..=0).contains(&speech.level_db)
        })
        || !(-60..=0).contains(&source.provider_gain_db)
        || source
            .tone
            .as_ref()
            .is_some_and(|tone| ToneSequence::new(&tone.sequence, tone.level_db).is_err())
        || source.morse.as_ref().is_some_and(|morse| {
            MorseRenderer::new(
                &morse.text,
                morse.speed_wpm,
                morse.frequency_hz,
                morse.level_db,
            )
            .is_err()
        })
    {
        return Err(MediaError::InvalidRequest);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn prepared_prefix(
    audio: PreparedAudio,
    first: &mut [f32; STREAM_CHUNK],
    admission: Option<Admission>,
) -> (WorkerStream, usize) {
    // PreparedAudio is nonempty and first has a fixed nonzero capacity.
    let count = first.len().min(audio.samples().len());
    first[..count].copy_from_slice(&audio.samples()[..count]);
    (WorkerStream::Prepared(audio, count, admission), count)
}

/// Select a segment's first playable source. Fallback is allowed only before PCM.
async fn open_source(
    source: &MediaSource,
    #[cfg(test)] (file, speech): (&Arc<Context>, &Arc<Context>),
    (control, generation): (&Arc<JobControl>, u64),
    stopping: &Arc<AtomicBool>,
    #[cfg(any(test, target_os = "linux"))] life: &Lifecycle,
    first: &mut [f32; STREAM_CHUNK],
    #[cfg(target_os = "linux")] ordinary: Option<&Arc<ordinary::Route>>,
) -> Option<(WorkerStream, usize)> {
    let cancellation = Cancellation {
        control,
        stopping,
        generation,
    };
    #[cfg(any(test, target_os = "linux"))]
    let gain = 10_f32.powf(f32::from(source.provider_gain_db) / 20.0);
    #[cfg(any(test, target_os = "linux"))]
    for provider in 0..2 {
        if control.is_cancelled(stopping, generation) {
            return None;
        }
        #[cfg(target_os = "linux")]
        if provider == 0
            && let (Some(route), Some(upload)) = (ordinary, &source.upload)
        {
            if let Ok(audio) = route.upload(upload, &cancellation, gain).await {
                return Some(prepared_prefix(
                    audio,
                    first,
                    Some(Admission::Upload(Arc::clone(route))),
                ));
            }
            if !route.active(&cancellation) {
                return None;
            }
            // Only the next authored fallback may replace a refused upload.
            continue;
        }
        #[cfg(target_os = "linux")]
        if provider == 0
            && source.upload.is_none()
            && let (Some(route), Some(path)) = (ordinary, &source.file)
        {
            if !route.active(&cancellation) {
                return None;
            }
            if let Ok(reader) = route.open(path, control, stopping, generation, life).await {
                let mut stream = WorkerStream::Ordinary(reader, gain);
                if let Ok(count @ 1..) = stream.read(first, &cancellation).await {
                    return Some((stream, count));
                }
            }
            if !route.active(&cancellation) {
                return None;
            }
            // Only the authored next source can replace this worker failure.
            yield_visit().await;
            continue;
        }
        #[cfg(test)]
        #[cfg(target_os = "linux")]
        let ordinary = if provider == 1 && source.speech.is_some() && speech.fixture_prompts {
            // Select the controlled descriptor before the first request. A failed
            // ordinary request must never retry through a local provider.
            if ordinary.is_some_and(|route| !route.active(&cancellation)) {
                return None;
            }
            None
        } else {
            ordinary
        };
        #[cfg(target_os = "linux")]
        if provider == 1
            && let (Some(route), Some(request)) = (ordinary, &source.speech)
        {
            if !route.active(&cancellation) {
                return None;
            }
            let fallback = source.tone.is_some() || source.morse.is_some();
            let prepared = route.speech(request, &cancellation, gain, fallback).await;
            if let Ok((audio, permit)) = prepared {
                return Some(prepared_prefix(
                    audio,
                    first,
                    Some(Admission::Speech(permit)),
                ));
            }
            if !route.active(&cancellation) {
                return None;
            }
            // The station retains the authored tone/Morse fallback. Do not
            // retry on the local speech engine after a service refusal.
            continue;
        }
        // Legacy provider fixtures exercise the same scheduling and retirement
        // rules. Installed stations can offer files or speech only via a route.
        #[cfg(test)]
        {
            let input = match provider {
                0 => match (&source.upload, &source.file) {
                    (Some(upload), _) => lifecycle::Input::Upload(file.clone(), upload.clone()),
                    (None, Some(path)) => lifecycle::Input::File(file.clone(), path.clone()),
                    (None, None) => continue,
                },
                _ => match &source.speech {
                    Some(s) => lifecycle::Input::Speech(speech.clone(), s.clone(), None),
                    None => continue,
                },
            };
            let request = lifecycle::Request {
                input,
                control: control.clone(),
                station: stopping.clone(),
                generation,
            };
            if let Ok(ticket) = life.submit(request) {
                let mut stream = WorkerStream::Provider(ticket, gain);
                if let Ok(n) = stream.read(first, &cancellation).await {
                    return Some((stream, n));
                }
            }
            yield_visit().await;
        }
    }
    let mut stream = if let Some(tone) = &source.tone {
        WorkerStream::Tone(
            ToneSequence::new(&tone.sequence, tone.level_db).expect("validated tone"),
        )
    } else if let Some(morse) = &source.morse {
        morse_stream(morse)
    } else {
        return None;
    };
    let count = stream.read(first, &cancellation).await.ok()?;
    (count != 0).then_some((stream, count))
}

fn morse_stream(source: &rpt_advanced_core::media::MorseSource) -> WorkerStream {
    WorkerStream::Morse(
        MorseRenderer::new(
            &source.text,
            source.speed_wpm,
            source.frequency_hz,
            source.level_db,
        )
        .expect("validated Morse"),
    )
}

/// Reclaim all endpoint storage on the producer, never on the audio callback.
fn reclaim(control: &JobControl, retired: &mut Consumer<(u64, SegmentConsumer)>) {
    while let Ok((_, consumer)) = retired.pop() {
        drop(consumer);
        control.consumer_outstanding.fetch_sub(1, Ordering::AcqRel);
    }
}

async fn write_chunk(
    writer: &mut FiniteWriter,
    mut samples: &[f32],
    cancelled: &impl Fn() -> bool,
) -> Result<(), MediaError> {
    while !samples.is_empty() {
        if cancelled() {
            return Err(MediaError::Cancelled);
        }
        let count = writer.offer(samples)?;
        samples = &samples[count..];
        if !samples.is_empty() {
            yield_visit().await;
        }
    }
    Ok(())
}

async fn produce(
    job: &mut WorkerJob,
    generation: u64,
    #[cfg(test)] (file, speech): (&Arc<Context>, &Arc<Context>),
    stopping: &Arc<AtomicBool>,
    #[cfg(any(test, target_os = "linux"))] lifecycle: &Lifecycle,
    open_ring: fn(
        u32,
        InboundPolicy,
    ) -> Result<(InboundProducer, InboundConsumer), crate::link::ring::RingError>,
    #[cfg(target_os = "linux")] ordinary: Option<&Arc<ordinary::Route>>,
) {
    let control = &job.control;
    control.failed.store(0, Ordering::Release);
    control.completed.store(0, Ordering::Release);
    let cancellation = Cancellation {
        control,
        stopping,
        generation,
    };
    let fallback = control.fallback_morse.load(Ordering::Acquire) == generation;
    let segments = match &job.source {
        WorkerSource::Prepared(_) => 1,
        WorkerSource::Program(program) => {
            if fallback {
                program.morse.len()
            } else {
                program.primary.len()
            }
        }
    };
    // Resolve every speech-bearing part before releasing the first audio of a
    // composed message. File-only sources still use the normal streaming path.
    let mut prepared = std::collections::VecDeque::new();
    if let WorkerSource::Program(program) = &job.source
        && !fallback
        && program.primary.len() > 1
    {
        for (index, source) in program.primary.iter().enumerate() {
            if source.speech.is_none() {
                continue;
            }
            let mut first = [0.0; STREAM_CHUNK];
            let Some((stream, count)) = open_source(
                source,
                #[cfg(test)]
                (file, speech),
                (control, generation),
                stopping,
                #[cfg(any(test, target_os = "linux"))]
                lifecycle,
                &mut first,
                #[cfg(target_os = "linux")]
                ordinary,
            )
            .await
            else {
                if !control.is_cancelled(stopping, generation) {
                    fail(control, generation);
                }
                return;
            };
            prepared.push_back((index, stream, first[..count].to_vec()));
        }
    }

    'segments: for index in 0..segments {
        // One playing ring plus one prepared successor. Reclaim before preparing
        // another; bounded lookahead avoids a forced worker wakeup between segments.
        loop {
            reclaim(control, &mut job.retired);
            if control.is_cancelled(stopping, generation) {
                return;
            }
            if control.consumer_outstanding.load(Ordering::Acquire) < 2
                && (index == 0 || job.ready.slots() != 0)
            {
                break;
            }
            yield_visit().await;
        }
        yield_visit().await;
        let mut first = [0.0; STREAM_CHUNK];
        let selected = match &job.source {
            WorkerSource::Prepared(audio) => {
                let mut stream = WorkerStream::Prepared(
                    audio.clone(),
                    0,
                    #[cfg(target_os = "linux")]
                    None,
                );
                stream
                    .read(&mut first, &cancellation)
                    .await
                    .ok()
                    .filter(|count| *count != 0)
                    .map(|count| (stream, count))
            }
            WorkerSource::Program(program) if fallback => {
                let mut stream = morse_stream(&program.morse[index]);
                stream
                    .read(&mut first, &cancellation)
                    .await
                    .ok()
                    .filter(|count| *count != 0)
                    .map(|count| (stream, count))
            }
            WorkerSource::Program(_) if prepared.front().is_some_and(|part| part.0 == index) => {
                let (_, stream, prefix) = prepared.pop_front().expect("next prepared part");
                first[..prefix.len()].copy_from_slice(&prefix);
                Some((stream, prefix.len()))
            }
            WorkerSource::Program(program) => {
                open_source(
                    &program.primary[index],
                    #[cfg(test)]
                    (file, speech),
                    (control, generation),
                    stopping,
                    #[cfg(any(test, target_os = "linux"))]
                    lifecycle,
                    &mut first,
                    #[cfg(target_os = "linux")]
                    ordinary,
                )
                .await
            }
        };
        let Some((mut stream, count)) = selected else {
            if !control.is_cancelled(stopping, generation) {
                fail(control, generation);
            }
            break 'segments;
        };
        #[cfg(target_os = "linux")]
        let admission = match &mut stream {
            WorkerStream::Prepared(_, _, permit) => permit.take(),
            _ => None,
        };
        #[cfg(target_os = "linux")]
        let ordinary_stream = match &stream {
            WorkerStream::Ordinary(stream, _) => Some(stream.admission()),
            _ => None,
        };
        let Ok((producer, ring)) = open_ring(stream.rate(), InboundPolicy::Media) else {
            fail(control, generation);
            break 'segments;
        };
        let progress = Arc::new(SegmentProgress::default());
        let Ok(mut writer) = FiniteWriter::new(producer, Arc::clone(&progress), stream.rate())
        else {
            fail(control, generation);
            break 'segments;
        };
        let delay = writer.delay();
        let cancelled = || control.is_cancelled(stopping, generation);
        let stopped_admitting = || {
            #[cfg(target_os = "linux")]
            if ordinary_stream
                .as_ref()
                .is_some_and(|route| !route.active(&cancellation))
            {
                return true;
            }
            cancelled()
        };
        let first_cancelled = || {
            #[cfg(target_os = "linux")]
            if admission.as_ref().is_some_and(|permit| match permit {
                Admission::Speech(permit) => !permit.current(),
                Admission::Upload(route) => !route.active(&cancellation),
            }) {
                return true;
            }
            stopped_admitting()
        };
        if write_chunk(&mut writer, &first[..count], &first_cancelled)
            .await
            .is_err()
            || first_cancelled()
        {
            if !control.is_cancelled(stopping, generation) {
                fail(control, generation);
            }
            break 'segments;
        }
        control.consumer_outstanding.fetch_add(1, Ordering::AcqRel);
        let consumer = SegmentConsumer {
            ring,
            progress: Arc::clone(&progress),
            consumed: 0,
            read_failed: false,
        };
        if let Err(rtrb::PushError::Full((_, _, consumer))) =
            job.ready.push((generation, delay, consumer))
        {
            drop(consumer);
            control.consumer_outstanding.fetch_sub(1, Ordering::AcqRel);
            fail(control, generation);
            break 'segments;
        }
        let mut chunk = [0.0; STREAM_CHUNK];
        let mut failed = false;
        loop {
            if control.is_cancelled(stopping, generation) {
                return;
            }
            yield_visit().await;
            match stream.read(&mut chunk, &cancellation).await {
                Ok(0) => break,
                Ok(count)
                    if write_chunk(&mut writer, &chunk[..count], &stopped_admitting)
                        .await
                        .is_ok() => {}
                _ => {
                    failed = true;
                    break;
                }
            }
        }
        if control.is_cancelled(stopping, generation) {
            return;
        }
        // EOF or error ends the provider lease even if the reader cannot accept padding.
        drop(stream);
        // Publish segment end only after duration and padding; readers drain the
        // finite budget even if the converter temporarily reports no output.
        let mut tail = writer.start_tail();
        while tail != 0 && !cancelled() {
            yield_visit().await;
            if writer.offer_tail(&mut tail).is_err() {
                failed = true;
                break;
            }
        }
        drop(writer);
        yield_visit().await;
        if control.is_cancelled(stopping, generation) {
            return;
        }
        if failed {
            fail(control, generation);
            break 'segments;
        }
    }
    if control.is_cancelled(stopping, generation) {
        return;
    }
    control.completed.store(generation, Ordering::Release);
    while !control.is_cancelled(stopping, generation) {
        reclaim(control, &mut job.retired);
        if control.consumer_outstanding.load(Ordering::Acquire) == 0 {
            break;
        }
        yield_visit().await;
    }
}

fn one_shot_done(job: &WorkerJob) -> bool {
    job.one_shot
        && (job.ready.is_abandoned()
            || if job.handled == 0 {
                job.control.abandoned.load(Ordering::Acquire)
            } else {
                job.control.requested.load(Ordering::Acquire) == job.handled
                    // A live reader may still request a Morse switch after producer EOF.
                    && job.control.cancelled.load(Ordering::Acquire) == job.handled
                    && job.control.consumer_outstanding.load(Ordering::Acquire) == 0
            })
}

fn fail(control: &JobControl, generation: u64) {
    control.failed.store(generation, Ordering::Release);
    control.completed.store(generation, Ordering::Release);
}

#[cfg(test)]
fn run_job(
    job: &mut WorkerJob,
    generation: u64,
    file: &Arc<Context>,
    speech: &Arc<Context>,
    stop: &Arc<AtomicBool>,
    open: fn(
        u32,
        InboundPolicy,
    ) -> Result<(InboundProducer, InboundConsumer), crate::link::ring::RingError>,
) {
    let life = Lifecycle::new().unwrap();
    let mut run = std::pin::pin!(produce(
        job,
        generation,
        (file, speech),
        stop,
        &life,
        open,
        #[cfg(target_os = "linux")]
        None,
    ));
    while run
        .as_mut()
        .poll(&mut std::task::Context::from_waker(Waker::noop()))
        .is_pending()
    {
        thread::sleep(Duration::from_millis(1));
    }
    life.drain_station(stop);
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;

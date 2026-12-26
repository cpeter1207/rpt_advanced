//! Keep speculative speech preparation outside the station and control owners.
use super::NativeMediaPreparer;
#[cfg(target_os = "linux")]
use super::speech_control::{Client, ConfirmedSet, ENDPOINT};
use rpt_advanced_core::{
    config::resources::generation::{RuntimeConfiguration, ScopedSpeechPrewarm},
    media::{MediaError, SpeechSource},
    runtime::OrdinaryMediaAuthority,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type Validity = (i64, i64);
pub(crate) type TimedSpeech = (OrdinaryMediaAuthority, SpeechSource, Validity);

const QUIET_MS: u64 = 250;
const POLL: Duration = Duration::from_millis(50);

/// Control and foreground media leases prevent idle speech work from consuming CPU.
pub(crate) struct Activity {
    origin: Instant,
    foreground: AtomicUsize,
    realtime: AtomicBool,
    quiet_until: AtomicU64,
    epoch: AtomicU64,
}

impl Default for Activity {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            foreground: AtomicUsize::new(0),
            realtime: AtomicBool::new(false),
            quiet_until: AtomicU64::new(QUIET_MS),
            epoch: AtomicU64::new(0),
        }
    }
}

impl Activity {
    fn now(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }

    fn defer(&self) {
        self.quiet_until
            .fetch_max(self.now().saturating_add(QUIET_MS), Ordering::Release);
        self.epoch.fetch_add(1, Ordering::Release);
    }

    /// Hold priority as long as a command, save or live media job is in progress.
    pub(crate) fn begin(self: &Arc<Self>) -> ActivityGuard {
        self.foreground.fetch_add(1, Ordering::AcqRel);
        self.defer();
        ActivityGuard(Arc::clone(self))
    }

    /// Retain the current qualified RX, TX and telemetry observation between control turns.
    pub(crate) fn observe(&self, busy: bool) {
        if self.realtime.swap(busy, Ordering::AcqRel) != busy {
            self.defer();
        }
    }

    fn interferes(&self, epoch: u64, now: u64) -> bool {
        self.foreground.load(Ordering::Acquire) != 0
            || self.realtime.load(Ordering::Acquire)
            || self.quiet_until.load(Ordering::Acquire) > now
            || self.epoch.load(Ordering::Acquire) != epoch
    }
}

/// Foreground owner whose drop also defers the next speculative request.
pub struct ActivityGuard(Arc<Activity>);

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        self.0.defer();
        self.0.foreground.fetch_sub(1, Ordering::Release);
    }
}

#[derive(Default)]
struct Pending {
    configuration: Option<(u64, Arc<RuntimeConfiguration>)>,
    timed: Option<Vec<TimedSpeech>>,
}

#[derive(Default)]
struct Selection {
    pending: Mutex<Pending>,
    revision: AtomicU64,
    wall: AtomicI64,
    stopping: AtomicBool,
}

/// One process-wide idle worker. Only the adopted configuration crosses this boundary.
pub(crate) struct Prewarm {
    selection: Arc<Selection>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl Prewarm {
    #[cfg(test)]
    pub(crate) fn fail_next_start_for_test() {
        TEST_START_FAILURE.set(true);
    }

    pub(crate) fn start(media: NativeMediaPreparer) -> std::io::Result<Self> {
        #[cfg(test)]
        if TEST_START_FAILURE.take() {
            return Err(std::io::Error::other("speech cache worker could not start"));
        }
        Self::start_with_priority(media, idle_priority)
    }

    fn start_with_priority(
        media: NativeMediaPreparer,
        idle_priority: impl FnOnce() -> bool + Send + 'static,
    ) -> std::io::Result<Self> {
        let budget = Duration::from_millis(u64::from(media.timeout_ms));
        Self::start_using(media, idle_priority, move |scope, model, request| {
            rptadv_media_ipc::prepare_on_air(Path::new(ENDPOINT), scope, model, request, budget)
        })
    }

    fn start_using<F>(
        media: NativeMediaPreparer,
        idle_priority: impl FnOnce() -> bool + Send + 'static,
        prepare: impl Fn(rptadv_media_ipc::OnAirScope, uuid::Uuid, rptadv_media_ipc::Speech) -> F
        + Send
        + 'static,
    ) -> std::io::Result<Self>
    where
        F: Future<Output = std::io::Result<Option<rptadv_media_ipc::Audio>>>,
    {
        let client = media.speech_selection.client();
        let activity = Arc::clone(&media.activity);
        let selection = Arc::new(Selection::default());
        let shared = Arc::clone(&selection);
        let thread = thread::Builder::new()
            .name("rpt-speech-warm".into())
            .spawn(move || {
                if idle_priority() {
                    run(&shared, &activity, client, prepare);
                }
            })?;
        Ok(Self {
            selection,
            thread: Some(thread),
        })
    }

    pub(crate) fn select(&self, configuration: Arc<RuntimeConfiguration>) {
        let mut slot = self
            .selection
            .pending
            .lock()
            .expect("speech warm selection");
        let revision = self.selection.revision.fetch_add(1, Ordering::AcqRel) + 1;
        let superseded = slot.configuration.replace((revision, configuration));
        let old_forecast = slot.timed.take();
        drop(slot);
        self.thread.as_ref().expect("warm worker").thread().unpark();
        drop((superseded, old_forecast));
    }

    pub(crate) fn observe_clock(&self, now: i64) {
        self.selection.wall.store(now, Ordering::Release);
    }

    pub(crate) fn schedule(&self, requests: Vec<TimedSpeech>) {
        self.selection.pending.lock().unwrap().timed = Some(requests);
        self.thread.as_ref().expect("warm worker").thread().unpark();
    }
}

impl Prewarm {
    pub(crate) fn request_stop(&self) {
        self.selection.stopping.store(true, Ordering::Release);
        self.thread.as_ref().expect("warm worker").thread().unpark();
    }

    #[must_use]
    pub(crate) fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

#[cfg(test)]
thread_local! {
    static TEST_START_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_RUNTIME_FAILURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BEFORE_DISPATCH: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
    static BEFORE_IDLE_PARK: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

impl Drop for Prewarm {
    fn drop(&mut self) {
        self.request_stop();
        // A stopped worker cannot reference a provider after the host unloads it.
        let _ = self.thread.take().expect("warm worker").join();
    }
}

#[cfg(target_os = "linux")]
fn idle_priority() -> bool {
    // SAFETY: only this thread's scheduler changes, with zero priority for SCHED_IDLE.
    idle_priority_using(|parameters| unsafe {
        libc::sched_setscheduler(0, libc::SCHED_IDLE, parameters)
    })
}

#[cfg(target_os = "linux")]
fn idle_priority_using(set_scheduler: impl FnOnce(&libc::sched_param) -> libc::c_int) -> bool {
    let parameters = libc::sched_param { sched_priority: 0 };
    if set_scheduler(&parameters) != 0 {
        return false;
    }
    // Linux I/O priority scope PROCESS with ID zero selects the calling thread.
    // Idle I/O priority is best effort for this scheduler.
    const PROCESS: libc::c_int = 1;
    const IO_IDLE: libc::c_int = 3 << 13;
    // SAFETY: arguments are the documented scalar scope, thread ID, and priority.
    let _ = unsafe { libc::syscall(libc::SYS_ioprio_set, PROCESS, 0, IO_IDLE) };
    true
}

#[cfg(not(target_os = "linux"))]
fn idle_priority() -> bool {
    false
}

#[derive(Default)]
struct Plan {
    desired: Vec<ScopedSpeechPrewarm>,
    pending: VecDeque<ScopedSpeechPrewarm>,
}

fn identity(source: &SpeechSource) -> (&std::ffi::OsStr, u32, i32, &str) {
    (
        source.model.as_os_str(),
        source.speed_percent,
        source.level_db,
        &source.text,
    )
}

impl Plan {
    fn replace(&mut self, mut desired: Vec<ScopedSpeechPrewarm>) {
        desired.retain(|item| !item.source.model.as_os_str().is_empty());
        let mut previous: HashSet<_> = self
            .desired
            .iter()
            .map(|item| identity(&item.source))
            .collect();
        let next: HashMap<_, _> = desired
            .iter()
            .map(|item| (identity(&item.source), &item.origins))
            .collect();
        // Warm new and changed content first. Preserve still-needed interrupted or queued jobs.
        let changed: Vec<_> = desired
            .iter()
            .filter(|item| previous.insert(identity(&item.source)))
            .cloned()
            .collect();
        self.pending.retain_mut(|item| {
            if let Some(origins) = next.get(&identity(&item.source)) {
                item.origins.clone_from(origins);
                true
            } else {
                false
            }
        });
        for source in changed.into_iter().rev() {
            self.pending.push_front(source);
        }
        self.desired = desired;
    }
}

#[cfg(target_os = "linux")]
async fn warm(
    request: impl Future<Output = std::io::Result<Option<rptadv_media_ipc::Audio>>>,
    cancelled: impl Fn() -> bool,
) -> Result<(), MediaError> {
    use std::{future::poll_fn, task::Poll};
    let mut request = std::pin::pin!(request);
    // A silent peer cannot postpone shutdown, foreground priority or expiry.
    // Dropping the pending request also closes its one-use channel.
    loop {
        tokio::select! {
            biased;
            result = poll_fn(|cx| {
                if cancelled() {
                    return Poll::Ready(Err(MediaError::Cancelled));
                }
                match request.as_mut().poll(cx) {
                    Poll::Pending => Poll::Pending,
                    Poll::Ready(_) if cancelled() => Poll::Ready(Err(MediaError::Cancelled)),
                    Poll::Ready(Ok(None)) => Poll::Ready(Ok(())),
                    Poll::Ready(Ok(Some(_))) => Poll::Ready(Err(MediaError::InvalidOutput)),
                    Poll::Ready(Err(_)) => Poll::Ready(Err(MediaError::Io)),
                }
            }) => return result,
            _ = tokio::time::sleep(POLL) => {}
        }
    }
}

#[cfg(target_os = "linux")]
fn run<F>(
    selection: &Selection,
    activity: &Activity,
    mut client: Client,
    prepare: impl Fn(rptadv_media_ipc::OnAirScope, uuid::Uuid, rptadv_media_ipc::Speech) -> F,
) where
    F: Future<Output = std::io::Result<Option<rptadv_media_ipc::Audio>>>,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build();
    #[cfg(test)]
    let runtime = if TEST_RUNTIME_FAILURE.take() {
        Err(std::io::Error::other("fixture runtime startup failure"))
    } else {
        runtime
    };
    let Ok(runtime) = runtime else {
        return;
    };
    let mut plan = Plan::default();
    let mut revision = 0;
    let mut configuration = None;
    let mut last: Option<Arc<ConfirmedSet>> = None;
    let mut timed = Vec::new();
    let mut cursor = 0;
    let mut static_first = false;
    while !selection.stopping.load(Ordering::Acquire) {
        let epoch = activity.epoch.load(Ordering::Acquire);
        if activity.interferes(epoch, activity.now()) {
            thread::park_timeout(POLL);
            continue;
        }
        let pending = std::mem::take(&mut *selection.pending.lock().unwrap());
        if let Some((selected, next)) = pending.configuration {
            revision = selected;
            plan.replace(next.scoped_speech_prewarm());
            configuration = Some(next);
            static_first = !plan.pending.is_empty();
            timed.clear();
            cursor = 0;
        }
        if let Some(forecast) = pending.timed {
            timed = forecast;
            cursor = 0;
        }
        let Some(configuration) = &configuration else {
            #[cfg(test)]
            if let Some(observe) = BEFORE_IDLE_PARK.take() {
                observe();
            }
            thread::park();
            continue;
        };
        let cancelled = || {
            selection.stopping.load(Ordering::Acquire)
                || selection.revision.load(Ordering::Acquire) != revision
                || activity.interferes(epoch, activity.now())
        };
        #[cfg(test)]
        if let Some(pause) = BEFORE_DISPATCH.take() {
            pause();
        }
        if cancelled() {
            continue;
        }
        let Some((set, changed)) = client.acknowledged(configuration) else {
            thread::park_timeout(POLL);
            continue;
        };
        if changed && last.as_ref().is_some_and(|prior| Arc::ptr_eq(prior, &set)) {
            // A fresh companion may have no PCM, even for an unchanged profile.
            plan.pending = plan.desired.iter().cloned().collect();
            static_first = !plan.pending.is_empty();
            cursor = 0;
        }
        last = Some(Arc::clone(&set));
        let expired = |end| selection.wall.load(Ordering::Acquire) >= end;
        while timed
            .get(cursor)
            .is_some_and(|(_, _, window)| expired(window.1))
        {
            cursor += 1;
        }
        let dispatch = |source: &SpeechSource, gain, window: Option<Validity>, offer| {
            let (scope, model, permit): (_, _, super::speech_control::Permit) = offer;
            let request = rptadv_media_ipc::Speech {
                text: zeroize::Zeroizing::new(source.text.clone()),
                speed_percent: source.speed_percent,
                level_db: gain,
                prewarm: true,
                literal: false,
                valid_from: window.map(|(start, _)| start),
            };
            runtime.block_on(warm(prepare(scope, model, request), || {
                cancelled() || !permit.current() || window.is_some_and(|(_, end)| expired(end))
            }))
        };
        if !static_first && let Some((owner, source, window)) = timed.get(cursor) {
            if let Some(offer) = client.offer(owner, &source.model)
                && dispatch(source, source.level_db, Some(*window), offer)
                    == Err(MediaError::Cancelled)
            {
                continue;
            }
            cursor += 1;
        } else if let Some(item) = plan.pending.front() {
            let offer = item.origins.iter().find_map(|(port, gain)| {
                let owner = set.origin(*port)?;
                Some((*gain, client.offer(owner, &item.source.model)?))
            });
            if let Some((gain, offer)) = offer
                && dispatch(&item.source, gain, None, offer) == Err(MediaError::Cancelled)
            {
                continue;
            }
            plan.pending.pop_front();
            static_first = false;
        } else {
            // Watch for a control reconnection even when the old plan was complete.
            thread::park_timeout(POLL);
        }
    }
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use super::*;

    fn source(text: &str) -> SpeechSource {
        SpeechSource {
            text: text.into(),
            model: "voice.onnx".into(),
            speed_percent: 100,
            level_db: 0,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn denied_idle_priority_discards_prewarm_but_keeps_foreground_speech_available() {
        use crate::media::text::tests::{SpeechFixture, preparer};
        use rpt_advanced_core::media::{Cancellation, SpeechRequest};

        let provider = Arc::new(SpeechFixture::default());
        let media = preparer(Arc::clone(&provider));
        let (release, ready) = std::sync::mpsc::channel();
        let warm = Prewarm::start_with_priority(media.clone(), move || {
            ready.recv_timeout(Duration::from_secs(2)).unwrap();
            idle_priority_using(|parameters| {
                assert_eq!(parameters.sched_priority, 0);
                -1
            })
        })
        .unwrap();
        warm.select(Arc::clone(
            crate::fixture::station::prepare(&[], &[]).runtime(),
        ));
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !warm.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(warm.is_finished(), "scheduler refusal must stop prewarming");
        drop(warm);
        assert!(provider.opened.lock().unwrap().is_empty());

        let mut spoken = media
            .open_speech_stream(&SpeechRequest {
                text: "foreground",
                model: Path::new("voice.onnx"),
                speed_percent: 100,
                level_db: 0,
                cancellation: &Cancellation::default(),
            })
            .unwrap();
        assert_eq!(spoken.sample_rate_hz(), 48_000);
        let mut samples = [0.0];
        assert_eq!(spoken.read(&mut samples, &|| false), Ok(1));
        assert_eq!(samples, [0.25]);
        assert_eq!(spoken.read(&mut samples, &|| false), Ok(0));
        assert_eq!(*provider.opened.lock().unwrap(), ["foreground"]);
    }

    #[test]
    fn idle_speech_runtime_failure_retires_the_worker_without_opening_media() {
        use crate::media::text::tests::{SpeechFixture, preparer};

        let provider = Arc::new(SpeechFixture::default());
        let media = preparer(Arc::clone(&provider));
        let warm = Prewarm::start_with_priority(media, || {
            TEST_RUNTIME_FAILURE.set(true);
            true
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !warm.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(warm.is_finished());
        drop(warm);
        assert!(provider.opened.lock().unwrap().is_empty());
    }

    #[test]
    fn unconfigured_prewarm_waits_and_wakes_for_the_first_selection() {
        use crate::media::text::tests::{SpeechFixture, preparer};

        let provider = Arc::new(SpeechFixture::default());
        let media = preparer(Arc::clone(&provider));
        media.activity.quiet_until.store(0, Ordering::Release);
        let (idle, at_idle) = std::sync::mpsc::channel();
        let (selected, at_dispatch) = std::sync::mpsc::channel();
        let warm = Prewarm::start_with_priority(media, move || {
            BEFORE_IDLE_PARK.set(Some(Box::new(move || idle.send(()).unwrap())));
            BEFORE_DISPATCH.set(Some(Box::new(move || selected.send(()).unwrap())));
            true
        })
        .unwrap();
        at_idle.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(provider.opened.lock().unwrap().is_empty());
        warm.select(Arc::clone(
            crate::fixture::station::prepare(&[], &[]).runtime(),
        ));
        at_dispatch.recv_timeout(Duration::from_secs(5)).unwrap();
        warm.request_stop();
        drop(warm);
        assert!(provider.opened.lock().unwrap().is_empty());
    }

    #[test]
    fn stopping_selected_prewarm_before_dispatch_leaves_speech_idle() {
        use crate::media::text::tests::{SpeechFixture, preparer};

        let provider = Arc::new(SpeechFixture::default());
        let media = preparer(Arc::clone(&provider));
        let (selected, at_dispatch) = std::sync::mpsc::channel();
        let (resume, paused) = std::sync::mpsc::channel();
        let warm = Prewarm::start_with_priority(media.clone(), move || {
            BEFORE_DISPATCH.set(Some(Box::new(move || {
                selected.send(()).unwrap();
                paused.recv_timeout(Duration::from_secs(5)).unwrap();
            })));
            true
        })
        .unwrap();

        warm.select(Arc::clone(
            crate::fixture::station::prepare(&[], &[]).runtime(),
        ));
        at_dispatch.recv_timeout(Duration::from_secs(5)).unwrap();
        warm.request_stop();
        resume.send(()).unwrap();
        drop(warm);
        assert!(provider.opened.lock().unwrap().is_empty());
    }

    #[test]
    fn warms_changed_jobs_before_remaining_jobs_and_discards_obsolete_work() {
        let port = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let other = "00000000-0000-4000-8000-000000000002".parse().unwrap();
        let scoped = |source: SpeechSource, port| ScopedSpeechPrewarm {
            origins: vec![(port, source.level_db)],
            source,
        };
        let mut plan = Plan::default();
        plan.replace(vec![
            scoped(source("active"), port),
            scoped(source("pending"), port),
            scoped(source("obsolete"), port),
        ]);
        assert_eq!(
            plan.pending.pop_front(),
            Some(scoped(source("active"), port))
        );
        let mut changed = source("active");
        changed.speed_percent = 95;
        let mut uncached = source("speech from another engine");
        uncached.model = "rhvoice-en-US".into();
        plan.replace(vec![
            scoped(source("active"), port),
            scoped(source("pending"), other),
            scoped(changed.clone(), port),
            scoped(changed.clone(), port),
            scoped(uncached.clone(), port),
        ]);
        assert_eq!(
            plan.pending.into_iter().collect::<Vec<_>>(),
            [
                scoped(changed, port),
                scoped(uncached, port),
                scoped(source("pending"), other)
            ]
        );
    }

    #[test]
    fn foreground_and_realtime_activity_cancel_preexisting_work_and_hold_new_work() {
        let activity = Arc::new(Activity::default());
        assert!(activity.interferes(0, 0));
        assert!(!activity.interferes(0, QUIET_MS));
        let foreground = activity.begin();
        let epoch = activity.epoch.load(Ordering::Acquire);
        assert!(activity.interferes(0, u64::MAX));
        assert!(activity.interferes(epoch, u64::MAX));
        drop(foreground);
        let epoch = activity.epoch.load(Ordering::Acquire);
        assert!(!activity.interferes(epoch, u64::MAX));
        activity.observe(true);
        let busy_epoch = activity.epoch.load(Ordering::Acquire);
        assert!(activity.interferes(busy_epoch, u64::MAX));
        activity.observe(false);
        assert!(activity.interferes(busy_epoch, u64::MAX));
        let epoch = activity.epoch.load(Ordering::Acquire);
        let quiet_until = activity.quiet_until.load(Ordering::Acquire);
        assert!(activity.interferes(epoch, quiet_until - 1));
        assert!(!activity.interferes(epoch, quiet_until));
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "prewarm_tests.rs"]
pub(crate) mod authority_tests;

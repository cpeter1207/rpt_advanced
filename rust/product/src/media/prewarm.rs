//! Keep speculative speech preparation outside the station and control owners.
use super::NativeMediaPreparer;
use rpt_advanced_core::{
    config::resources::generation::RuntimeConfiguration,
    media::{MediaError, SpeechSource},
};
use std::{
    collections::{HashSet, VecDeque},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type TimedSpeech = (SpeechSource, super::speech::Validity);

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
struct Selection {
    pending: Mutex<Option<(u64, Arc<RuntimeConfiguration>)>>,
    revision: AtomicU64,
    timed: Mutex<Option<Vec<TimedSpeech>>>,
    stopping: AtomicBool,
}

/// One process-wide idle worker. The control owner sends only an already accepted configuration.
pub(crate) struct Prewarm {
    selection: Arc<Selection>,
    thread: Option<JoinHandle<()>>,
}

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
        let selection = Arc::new(Selection::default());
        let shared = Arc::clone(&selection);
        let thread = thread::Builder::new()
            .name("rpt-speech-warm".into())
            .spawn(move || {
                if idle_priority() {
                    run(&shared, &media);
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
        let superseded = slot.replace((revision, configuration));
        drop(slot);
        self.thread.as_ref().expect("warm worker").thread().unpark();
        drop(superseded);
    }

    pub(crate) fn schedule(&self, requests: Vec<TimedSpeech>) {
        *self.selection.timed.lock().unwrap() = Some(requests);
        self.thread.as_ref().expect("warm worker").thread().unpark();
    }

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
    static BEFORE_DISPATCH: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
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
    // Idle I/O priority is best effort and inherited by the Piper child.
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
    desired: Vec<SpeechSource>,
    pending: VecDeque<SpeechSource>,
}

fn identity(source: &SpeechSource) -> (&Path, u32, i32, &str) {
    (
        &source.model,
        source.speed_percent,
        source.level_db,
        &source.text,
    )
}

impl Plan {
    fn replace(&mut self, mut desired: Vec<SpeechSource>) {
        desired.retain(|source| !source.model.as_os_str().is_empty());
        let mut previous: HashSet<_> = self.desired.iter().map(identity).collect();
        let next: HashSet<_> = desired.iter().map(identity).collect();
        // Warm new and changed content first. Preserve still-needed interrupted or queued jobs.
        let changed: Vec<_> = desired
            .iter()
            .filter(|source| previous.insert(identity(source)))
            .cloned()
            .collect();
        self.pending
            .retain(|source| next.contains(&identity(source)));
        for source in changed.into_iter().rev() {
            self.pending.push_front(source);
        }
        self.desired = desired;
    }
}

fn run(selection: &Selection, media: &NativeMediaPreparer) {
    let mut plan = Plan::default();
    let mut revision = 0;
    let mut timed: VecDeque<TimedSpeech> = VecDeque::new();
    let mut static_first = false;
    while !selection.stopping.load(Ordering::Acquire) {
        if let Some(requests) = selection.timed.lock().unwrap().take() {
            timed = requests.into();
        }
        let wall = media.speech_wall_time();
        timed.retain(|(_, (_, until))| wall < *until);
        if plan.pending.is_empty()
            && timed.is_empty()
            && selection.revision.load(Ordering::Acquire) == revision
        {
            thread::park();
            continue;
        }
        let epoch = media.activity.epoch.load(Ordering::Acquire);
        if media.activity.interferes(epoch, media.activity.now()) {
            thread::park_timeout(POLL);
            continue;
        }
        let next = selection
            .pending
            .lock()
            .expect("speech warm selection")
            .take();
        if let Some((selected, configuration)) = next {
            revision = selected;
            plan.replace(configuration.speech_prewarm());
            static_first = !plan.pending.is_empty();
        }
        let cancelled = || {
            selection.stopping.load(Ordering::Acquire)
                || selection.revision.load(Ordering::Acquire) != revision
                || media.activity.interferes(epoch, media.activity.now())
        };
        #[cfg(test)]
        if let Some(pause) = BEFORE_DISPATCH.take() {
            pause();
        }
        if cancelled() {
            continue;
        }
        if !static_first && let Some((source, window)) = timed.pop_front() {
            let expired = || media.speech_wall_time() >= window.1;
            let stop = || expired() || cancelled();
            if media.warm_timed_speech(&source, window, wall, &stop) == Err(MediaError::Cancelled)
                && !expired()
            {
                timed.push_front((source, window));
            }
        } else if let Some(source) = plan.pending.pop_front() {
            match media.warm_speech(&source, &cancelled) {
                Err(error) if error == MediaError::Cancelled || cancelled() => {
                    plan.pending.push_front(source);
                }
                _ => static_first = false,
            }
        }
    }
}

#[cfg(test)]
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
        let now = media.speech_wall_time();
        warm.schedule(vec![(source("priority denied"), (now, now + 60))]);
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

        let now = media.speech_wall_time();
        warm.schedule(vec![(source("scheduled speech"), (now, now + 60))]);
        at_dispatch.recv_timeout(Duration::from_secs(5)).unwrap();
        warm.request_stop();
        resume.send(()).unwrap();
        drop(warm);
        assert!(provider.opened.lock().unwrap().is_empty());
    }

    #[test]
    fn warms_changed_jobs_before_remaining_jobs_and_discards_obsolete_work() {
        let mut plan = Plan::default();
        plan.replace(vec![
            source("active"),
            source("pending"),
            source("obsolete"),
        ]);
        assert_eq!(plan.pending.pop_front(), Some(source("active")));
        let mut changed = source("active");
        changed.speed_percent = 95;
        let mut uncached = source("speech from another engine");
        uncached.model = "rhvoice-en-US".into();
        plan.replace(vec![
            source("active"),
            source("pending"),
            changed.clone(),
            changed.clone(),
            uncached.clone(),
        ]);
        assert_eq!(
            plan.pending.into_iter().collect::<Vec<_>>(),
            [changed, uncached, source("pending")]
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

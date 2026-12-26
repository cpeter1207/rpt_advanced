//! Bounded file setup and retirement off the station producer.
use super::JobControl;
#[cfg(test)]
use super::{Cancellation, Context, ProviderStream, StreamStep, raw_cancellation};
use rpt_advanced_core::media::MediaError;
#[cfg(test)]
use rpt_advanced_core::media::{PreparedAudio, SpeechSource, UploadedSound};
#[cfg(test)]
use std::time::Instant;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, atomic::AtomicBool},
    thread::{self, JoinHandle},
};

pub(super) enum Input {
    #[cfg(target_os = "linux")]
    OrdinaryFile(PathBuf),
    #[cfg(test)]
    File(Arc<Context>, PathBuf),
    #[cfg(test)]
    Upload(Arc<Context>, UploadedSound),
    #[cfg(test)]
    Speech(Arc<Context>, SpeechSource, Option<Instant>),
}

pub(super) struct Request {
    pub(super) input: Input,
    pub(super) control: Arc<JobControl>,
    pub(super) station: Arc<AtomicBool>,
    pub(super) generation: u64,
}

pub(super) enum Opened {
    #[cfg(test)]
    Provider(ProviderStream),
    #[cfg(target_os = "linux")]
    OrdinaryFile(std::fs::File, Result<u32, MediaError>),
    #[cfg(test)]
    Speech(SpeechPlayback),
}

#[cfg(test)]
pub(super) struct SpeechPlayback {
    audio: PreparedAudio,
    offset: usize,
}

#[cfg(test)]
impl SpeechPlayback {
    pub(super) fn sample_rate_hz(&self) -> u32 {
        self.audio.sample_rate_hz()
    }

    pub(super) fn step(&mut self, output: &mut [f32]) -> StreamStep {
        let data = &self.audio.samples()[self.offset..];
        let count = data.len().min(output.len());
        if count == 0 {
            return StreamStep::Eof;
        }
        output[..count].copy_from_slice(&data[..count]);
        self.offset += count;
        StreamStep::Samples(count)
    }
}

impl Request {
    fn open(self) -> Result<Opened, MediaError> {
        if self.control.is_cancelled(&self.station, self.generation) {
            return Err(MediaError::Cancelled);
        }
        #[cfg(test)]
        let cancel = Cancellation {
            control: &self.control,
            stopping: &self.station,
            generation: self.generation,
        };
        #[cfg(test)]
        let raw = raw_cancellation(&cancel);
        match self.input {
            #[cfg(test)]
            Input::File(context, path) => context.open_path(&path, &raw).map(Opened::Provider),
            #[cfg(target_os = "linux")]
            Input::OrdinaryFile(path) => {
                use std::os::unix::fs::OpenOptionsExt;
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(path)
                    .map_err(|_| MediaError::Io)?;
                if !file.metadata().map_err(|_| MediaError::Io)?.is_file() {
                    return Err(MediaError::InvalidRequest);
                }
                Ok(Opened::OrdinaryFile(
                    file,
                    crate::media::upload::installed_uid(),
                ))
            }
            #[cfg(test)]
            Input::Upload(context, upload) => {
                super::super::upload::with_path(&upload, |path| context.open_path(path, &raw))
                    .map(Opened::Provider)
            }
            #[cfg(test)]
            Input::Speech(context, source, deadline) => {
                // Make the whole reply available before releasing its first sample.
                let audio = context.render_speech(&source, None, 0, &|| {
                    self.control.is_cancelled(&self.station, self.generation)
                        || deadline.is_some_and(|until| Instant::now() >= until)
                })?;
                Ok(Opened::Speech(SpeechPlayback { audio, offset: 0 }))
            }
        }
    }
}

enum Phase {
    Queued(Request),
    InFlight,
    Ready(Result<Opened, MediaError>),
    Active,
    Retire(Opened),
}

struct Entry {
    id: u64,
    station: Arc<AtomicBool>,
    phase: Phase,
    abandoned: bool,
}

#[derive(Default)]
struct Entries {
    next_id: u64,
    jobs: VecDeque<Entry>,
    stop: bool,
}

impl Entries {
    fn index(&self, id: u64) -> usize {
        // IDs increase on append, and removal preserves the remaining order.
        self.jobs
            .binary_search_by_key(&id, |entry| entry.id)
            .unwrap()
    }
}

#[derive(Default)]
struct Registry {
    state: Mutex<Entries>,
    changed: Condvar,
}

pub(in crate::media) struct Lifecycle {
    shared: Arc<Registry>,
    workers: Vec<JoinHandle<()>>,
    pub(super) activity: Arc<super::super::prewarm::Activity>,
}

enum Work {
    Open(u64, Request),
    Close(u64, Opened),
}

#[cfg(test)]
thread_local! {
    static REFUSE_OPEN_WORKER_START: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

impl Lifecycle {
    #[cfg(test)]
    pub(in crate::media) fn new() -> Result<Self, MediaError> {
        Self::with_activity(Arc::default())
    }

    #[cfg(test)]
    pub(in crate::media) fn refuse_next_open_worker_start() {
        REFUSE_OPEN_WORKER_START.set(true);
    }

    pub(in crate::media) fn with_activity(
        activity: Arc<super::super::prewarm::Activity>,
    ) -> Result<Self, MediaError> {
        let mut this = Self {
            shared: Arc::new(Registry::default()),
            workers: Vec::new(),
            activity,
        };
        // One setup and one cleanup lane are independent. Additional workers scale with available CPUs.
        let lanes = thread::available_parallelism().map_or(1, usize::from);
        for retire in [true, false] {
            for _ in 0..lanes {
                #[cfg(test)]
                if !retire && REFUSE_OPEN_WORKER_START.replace(false) {
                    return Err(MediaError::Io);
                }
                let shared = Arc::clone(&this.shared);
                let name = if retire {
                    "rpt-media-reap"
                } else {
                    "rpt-media-open"
                };
                this.workers.push(
                    thread::Builder::new()
                        .name(name.into())
                        .spawn(move || run(&shared, retire))
                        .map_err(|_| MediaError::Io)?,
                );
            }
        }
        Ok(this)
    }

    /// Size of the first registry allocation for the worker's fault fixture.
    #[cfg(test)]
    pub(super) fn first_submission_allocation_bytes() -> usize {
        let mut jobs = VecDeque::<Entry>::new();
        jobs.try_reserve(1).unwrap();
        jobs.capacity() * std::mem::size_of::<Entry>()
    }

    pub(super) fn submit(&self, request: Request) -> Result<Ticket, MediaError> {
        let mut state = self.shared.state.lock().unwrap();
        let id = state.next_id.checked_add(1).ok_or(MediaError::Io)?;
        state.jobs.try_reserve(1).map_err(|_| MediaError::Io)?;
        state.next_id = id;
        state.jobs.push_back(Entry {
            id,
            station: Arc::clone(&request.station),
            phase: Phase::Queued(request),
            abandoned: false,
        });
        self.shared.changed.notify_all();
        Ok(Ticket {
            shared: Arc::clone(&self.shared),
            id,
            stream: None,
        })
    }

    pub(super) fn drain_station(&self, station: &Arc<AtomicBool>) {
        let state = self.shared.state.lock().unwrap();
        drop(
            self.shared
                .changed
                .wait_while(state, |s| {
                    s.jobs.iter().any(|e| Arc::ptr_eq(&e.station, station))
                })
                .unwrap(),
        );
    }
}

impl Drop for Lifecycle {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().stop = true;
        self.shared.changed.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn run(shared: &Registry, retire: bool) {
    loop {
        let work = {
            let mut state = shared.state.lock().unwrap();
            loop {
                let work = state.jobs.iter_mut().find_map(|entry| {
                    match (std::mem::replace(&mut entry.phase, Phase::InFlight), retire) {
                        (Phase::Retire(stream), true) => Some(Work::Close(entry.id, stream)),
                        (Phase::Queued(request), false) => Some(Work::Open(entry.id, request)),
                        (phase, _) => {
                            entry.phase = phase;
                            None
                        }
                    }
                });
                if let Some(work) = work {
                    break work;
                }
                if state.stop && state.jobs.is_empty() {
                    return;
                }
                state = shared.changed.wait(state).unwrap();
            }
        };
        match work {
            Work::Open(id, request) => {
                let result = request.open();
                let mut state = shared.state.lock().unwrap();
                let pos = state.index(id);
                if state.jobs[pos].abandoned {
                    match result {
                        Ok(stream) => state.jobs[pos].phase = Phase::Retire(stream),
                        Err(_) => {
                            state.jobs.remove(pos);
                        }
                    }
                } else {
                    state.jobs[pos].phase = Phase::Ready(result);
                }
            }
            Work::Close(id, stream) => {
                drop(stream);
                let mut state = shared.state.lock().unwrap();
                let pos = state.index(id);
                state.jobs.remove(pos);
            }
        }
        shared.changed.notify_all();
    }
}

/// Registration reserves its retirement slot before any open, so Drop only moves ownership.
pub(super) struct Ticket {
    shared: Arc<Registry>,
    id: u64,
    pub(super) stream: Option<Opened>,
}

impl Ticket {
    #[cfg(test)]
    pub(super) fn wait_for_unclaimed_stream(&self, timeout: std::time::Duration) -> bool {
        let state = self.shared.state.lock().unwrap();
        let (state, _) = self
            .shared
            .changed
            .wait_timeout_while(state, timeout, |state| {
                matches!(
                    state.jobs[state.index(self.id)].phase,
                    Phase::Queued(_) | Phase::InFlight
                )
            })
            .unwrap();
        matches!(state.jobs[state.index(self.id)].phase, Phase::Ready(Ok(_)))
    }

    pub(super) fn take_ready(&mut self) -> Result<bool, MediaError> {
        let mut state = self.shared.state.lock().unwrap();
        let pos = state.index(self.id);
        let phase = std::mem::replace(&mut state.jobs[pos].phase, Phase::Active);
        let Phase::Ready(result) = phase else {
            state.jobs[pos].phase = phase;
            return Ok(false);
        };
        self.stream = Some(result?);
        Ok(true)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().unwrap();
        let pos = state.index(self.id);
        let entry = &mut state.jobs[pos];
        entry.abandoned = true;
        match std::mem::replace(&mut entry.phase, Phase::InFlight) {
            Phase::Ready(Ok(s)) | Phase::Retire(s) => entry.phase = Phase::Retire(s),
            Phase::Active if self.stream.is_some() => {
                entry.phase = Phase::Retire(self.stream.take().unwrap())
            }
            Phase::InFlight => {}
            Phase::Queued(_) | Phase::Ready(Err(_)) | Phase::Active => {
                state.jobs.remove(pos);
            }
        }
        self.shared.changed.notify_all();
    }
}

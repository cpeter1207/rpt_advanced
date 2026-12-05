//! Shared setup and retirement workers for exclusively owned, transferable provider streams.
use super::{Cancellation, Context, JobControl, ProviderStream, StreamStep, raw_cancellation};
use rpt_advanced_core::media::{MediaError, PreparedAudio, SpeechSource, UploadedSound};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, atomic::AtomicBool},
    thread::{self, JoinHandle},
    time::Instant,
};

pub(super) enum Input {
    File(PathBuf),
    Upload(UploadedSound),
    Speech(SpeechSource, Option<Instant>),
}

pub(super) struct Request {
    pub(super) context: Arc<Context>,
    pub(super) input: Input,
    pub(super) control: Arc<JobControl>,
    pub(super) station: Arc<AtomicBool>,
    pub(super) generation: u64,
}

pub(super) enum Opened {
    Provider(ProviderStream),
    Speech(SpeechPlayback),
}

pub(super) struct SpeechPlayback {
    audio: PreparedAudio,
    offset: usize,
}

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
        let cancel = Cancellation {
            control: &self.control,
            stopping: &self.station,
            generation: self.generation,
        };
        let raw = raw_cancellation(&cancel);
        let context = self.context;
        match self.input {
            Input::File(path) => context.open_path(&path, &raw).map(Opened::Provider),
            Input::Upload(upload) => {
                super::super::upload::with_path(&upload, |path| context.open_path(path, &raw))
                    .map(Opened::Provider)
            }
            Input::Speech(source, deadline) => {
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
    Opening,
    Ready(Result<Opened, MediaError>),
    Active,
    Retire(Opened),
    Closing,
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

impl Lifecycle {
    #[cfg(test)]
    pub(in crate::media) fn new() -> Result<Self, MediaError> {
        Self::with_activity(Arc::default())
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
                let job = state.jobs.iter_mut().find(|e| {
                    matches!(
                        (&e.phase, retire),
                        (Phase::Retire(_), true) | (Phase::Queued(_), false)
                    )
                });
                if let Some(entry) = job {
                    let phase = std::mem::replace(
                        &mut entry.phase,
                        if retire {
                            Phase::Closing
                        } else {
                            Phase::Opening
                        },
                    );
                    break match phase {
                        Phase::Retire(stream) => Work::Close(entry.id, stream),
                        Phase::Queued(request) => Work::Open(entry.id, request),
                        _ => unreachable!(),
                    };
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

/// Registration reserves its retirement slot before any descriptor call, so Drop only moves ownership.
pub(super) struct Ticket {
    shared: Arc<Registry>,
    id: u64,
    pub(super) stream: Option<Opened>,
}

impl Ticket {
    pub(super) fn take_ready(&mut self) -> Result<bool, MediaError> {
        let mut state = self.shared.state.lock().unwrap();
        let pos = state.index(self.id);
        if !matches!(state.jobs[pos].phase, Phase::Ready(_)) {
            return Ok(false);
        }
        let Phase::Ready(result) = std::mem::replace(&mut state.jobs[pos].phase, Phase::Active)
        else {
            unreachable!()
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
        match std::mem::replace(&mut entry.phase, Phase::Opening) {
            Phase::Ready(Ok(s)) => entry.phase = Phase::Retire(s),
            Phase::Active if self.stream.is_some() => {
                entry.phase = Phase::Retire(self.stream.take().unwrap())
            }
            Phase::Opening => {}
            Phase::Queued(_) | Phase::Ready(Err(_)) | Phase::Active => {
                state.jobs.remove(pos);
            }
            _ => unreachable!(),
        }
        self.shared.changed.notify_all();
    }
}

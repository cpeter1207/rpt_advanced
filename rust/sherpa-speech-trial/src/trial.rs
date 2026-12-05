//! Optional ABI-compatible Sherpa experiment. No default builds link Sherpa.
#[path = "cache.rs"]
mod cache;
#[path = "engine.rs"]
mod engine;
#[path = "../../media-support/src/sentences.rs"]
mod sentences;

use self::{
    cache::{Cache, Clip, SentenceKey},
    engine::Engine,
};
use crate::{
    MediaError,
    abi::{RawStep, STEP_EOF, STEP_FORMAT_READY, STEP_SAMPLES},
    process,
};
use std::{
    mem::MaybeUninit,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SENTENCE_PAUSE_MS: u32 = 80;
// Cold ARM model initialization alone can approach the external Piper timeout.
const COLD_SYNTHESIS_BUDGET: Duration = Duration::from_secs(90);

type LoadedEngine = Option<(PathBuf, Engine)>;
type IdleEngine = Mutex<LoadedEngine>;

#[derive(Default)]
pub(crate) struct Trial {
    cache: Arc<Mutex<Cache>>,
    idle_engine: Arc<IdleEngine>,
    foreground: Mutex<Option<Worker>>,
    background: Mutex<Option<Worker>>,
}

pub(crate) fn selected(model: &Path) -> bool {
    model
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".sherpa.onnx"))
}

impl Trial {
    pub(crate) fn open(
        &self,
        model: &Path,
        text: &str,
        speed_percent: u32,
        level_db: i32,
        timeout: Duration,
    ) -> Result<Stream, MediaError> {
        let idle = process::is_background();
        let workers = if idle {
            &self.background
        } else {
            &self.foreground
        };
        let mut worker = workers.lock().map_err(|_| MediaError::Io)?;
        if worker.is_none() {
            *worker = Some(Worker::spawn(
                Arc::clone(&self.cache),
                Arc::clone(&self.idle_engine),
                idle,
            )?);
        }
        let (output, receiver) = mpsc::sync_channel(2);
        let stop = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let deadline = Instant::now() + timeout.max(COLD_SYNTHESIS_BUDGET);
        let job = Job {
            model: model.to_owned(),
            text: text.to_owned(),
            speed_percent,
            output,
            stop: Arc::clone(&stop),
            ready: Arc::clone(&ready),
            deadline,
            idle,
            buffered: !idle && std::env::var_os("RPTADV_SHERPA_EAGER").is_none(),
        };
        worker
            .as_ref()
            .and_then(|worker| worker.input.as_ref())
            .ok_or(MediaError::Io)?
            .try_send(job)
            .map_err(|_| MediaError::Io)?;
        Ok(Stream {
            receiver,
            stop,
            ready,
            deadline,
            gain: 10_f32.powf(level_db as f32 / 20.0),
            frame: None,
            position: 0,
        })
    }
}

struct Worker {
    input: Option<SyncSender<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn spawn(
        cache: Arc<Mutex<Cache>>,
        idle_engine: Arc<IdleEngine>,
        idle: bool,
    ) -> Result<Self, MediaError> {
        let (input, jobs) = mpsc::sync_channel::<Job>(1);
        let thread = thread::Builder::new()
            .name(if idle { "sherpa-warm" } else { "sherpa-speech" }.into())
            .spawn(move || {
                // The warm owner carries the caller's policy. Never warm at normal priority.
                if idle && !process::is_background() {
                    return;
                }
                loop {
                    match jobs.recv_timeout(Duration::from_secs(60)) {
                        Ok(job) => {
                            let mut engine = None;
                            let status = prepare(&job, &cache, &idle_engine, &mut engine);
                            if let Some(engine) = engine {
                                if let Ok(mut slot) = idle_engine.lock() {
                                    let previous = slot.replace(engine);
                                    drop(slot);
                                    drop(previous);
                                }
                            }
                            let _ = job.output.send(Message::Finished(status));
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            if let Ok(mut cache) = cache.lock() {
                                cache.expire(Instant::now());
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|_| MediaError::Io)?;
        Ok(Self {
            input: Some(input),
            thread: Some(thread),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.input.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Job {
    model: PathBuf,
    text: String,
    speed_percent: u32,
    output: SyncSender<Message>,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    deadline: Instant,
    idle: bool,
    buffered: bool,
}

impl Job {
    fn check(&self) -> Result<(), MediaError> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(MediaError::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(MediaError::TimedOut);
        }
        Ok(())
    }

    fn send(&self, message: Message) -> Result<(), MediaError> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(MediaError::Cancelled);
        }
        self.output.send(message).map_err(|_| MediaError::Cancelled)
    }
}

fn prepare(
    job: &Job,
    cache: &Mutex<Cache>,
    idle_engine: &IdleEngine,
    loaded: &mut LoadedEngine,
) -> Result<(), MediaError> {
    job.check()?;
    let sentences = sentences::split(&job.text);
    if sentences.is_empty() {
        return Err(MediaError::InvalidRequest);
    }
    let mut pause = None;
    let mut backed = Vec::new();
    for (index, text) in sentences.into_iter().enumerate() {
        job.check()?;
        let key = SentenceKey {
            model: job.model.clone(),
            speed_percent: job.speed_percent,
            text: text.to_owned(),
        };
        let existing = cache.try_lock().ok().and_then(|mut cache| {
            if job.idle {
                cache.peek(&key, Instant::now())
            } else {
                cache.get(&key, Instant::now())
            }
        });
        let clip = if let Some(clip) = existing {
            clip
        } else {
            if !loaded.as_ref().is_some_and(|(path, _)| path == &job.model) {
                // Release the previous model before allocating another ONNX session on the Pi.
                *loaded = None;
                // Borrow a prewarmed session without waiting for another synthesis job.
                let spare = idle_engine.try_lock().ok().and_then(|mut slot| slot.take());
                *loaded = match spare {
                    Some(engine) if engine.0 == job.model => Some(engine),
                    previous => {
                        drop(previous);
                        Some((job.model.clone(), Engine::load(&job.model)?))
                    }
                };
            }
            let engine = &loaded.as_ref().ok_or(MediaError::Io)?.1;
            let clip = Clip {
                rate: engine.rate(),
                samples: engine.sentence(text, job.speed_percent, Arc::clone(&job.stop))?,
            };
            job.check()?;
            if let Ok(mut cache) = cache.try_lock() {
                cache.insert(key, clip.clone(), Instant::now());
            }
            clip
        };
        if index == 0 {
            job.send(Message::Format(clip.rate))?;
            pause = Some(Arc::<[f32]>::from(vec![
                0.0;
                (clip.rate * SENTENCE_PAUSE_MS / 1_000)
                    as usize
            ]));
        }
        let pause = pause.as_ref().ok_or(MediaError::Io)?;
        if job.buffered {
            backed.push(clip.samples);
        } else {
            if index != 0 {
                job.send(Message::Audio(Arc::clone(pause)))?;
            }
            job.send(Message::Audio(clip.samples))?;
        }
    }
    job.ready.store(true, Ordering::Release);
    let pause = pause.ok_or(MediaError::Io)?;
    for (index, clip) in backed.into_iter().enumerate() {
        if index != 0 {
            job.send(Message::Audio(Arc::clone(&pause)))?;
        }
        job.send(Message::Audio(clip))?;
    }
    Ok(())
}

enum Message {
    Format(u32),
    Audio(Arc<[f32]>),
    Finished(Result<(), MediaError>),
}

pub(crate) struct Stream {
    receiver: Receiver<Message>,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    deadline: Instant,
    gain: f32,
    frame: Option<Arc<[f32]>>,
    position: usize,
}

impl Stream {
    pub(crate) fn step(&mut self, output: &mut [MaybeUninit<f32>]) -> Result<RawStep, MediaError> {
        if self.frame.is_none() {
            match self.receiver.try_recv() {
                Ok(Message::Format(rate)) => {
                    return Ok(RawStep {
                        kind: STEP_FORMAT_READY,
                        sample_rate_hz: rate,
                        ..RawStep::default()
                    });
                }
                Ok(Message::Audio(clip)) => {
                    self.frame = Some(clip);
                    self.position = 0;
                }
                Ok(Message::Finished(status)) => {
                    return status.map(|()| RawStep {
                        kind: STEP_EOF,
                        ..RawStep::default()
                    });
                }
                Err(TryRecvError::Empty) => {
                    if !self.ready.load(Ordering::Acquire) && Instant::now() >= self.deadline {
                        return Err(MediaError::TimedOut);
                    }
                    return Ok(RawStep::default());
                }
                Err(TryRecvError::Disconnected) => return Err(MediaError::ProcessFailed),
            }
        }
        let frame = self.frame.as_ref().ok_or(MediaError::Io)?;
        let count = (frame.len() - self.position).min(output.len());
        for (target, value) in output
            .iter_mut()
            .zip(&frame[self.position..self.position + count])
        {
            target.write(value * self.gain);
        }
        self.position += count;
        if self.position == frame.len() {
            self.frame = None;
        }
        Ok(RawStep {
            kind: STEP_SAMPLES,
            samples: count,
            ..RawStep::default()
        })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_audio_can_finish_after_the_synthesis_deadline() {
        let (send, receiver) = mpsc::sync_channel(2);
        let ready = Arc::new(AtomicBool::new(true));
        let mut stream = Stream {
            receiver,
            stop: Arc::new(AtomicBool::new(false)),
            ready,
            deadline: Instant::now() - Duration::from_millis(5),
            gain: 1.0,
            frame: None,
            position: 0,
        };
        let mut samples = [MaybeUninit::uninit(); 1];
        assert_eq!(stream.step(&mut samples).unwrap(), RawStep::default());
        send.send(Message::Audio(vec![0.5, -0.5].into())).unwrap();
        send.send(Message::Finished(Ok(()))).unwrap();
        assert_eq!(stream.step(&mut samples).unwrap().samples, 1);
        assert_eq!(stream.step(&mut samples).unwrap().samples, 1);
        assert_eq!(stream.step(&mut samples).unwrap().kind, STEP_EOF);
    }
}

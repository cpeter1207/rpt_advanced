//! The adapter sends one literal request at a time to a resident Sherpa process.
use crate::{
    Config, MediaError,
    abi::{RawStep, STEP_EOF, STEP_FORMAT_READY, STEP_SAMPLES},
    process::{self, ReaperGuard, reap_process, retry_interrupted, set_nonblocking},
};
use std::{
    borrow::Cow,
    io::{self, Read, Write},
    mem::MaybeUninit,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    process::{ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const WORKER: &str = match option_env!("RPTADV_SHERPA_WORKER_PATH") {
    Some(path) => path,
    None if cfg!(target_arch = "aarch64") => {
        "/usr/lib/aarch64-linux-gnu/rpt_advanced/sherpa/sherpa-speech"
    }
    None if cfg!(target_arch = "x86_64") => {
        "/usr/lib/x86_64-linux-gnu/rpt_advanced/sherpa/sherpa-speech"
    }
    None => "/usr/libexec/rpt-advanced/sherpa-speech",
};
const AMY: &str = "/usr/share/rpt-advanced/voices/amy-low/amy-low.sherpa.onnx";
const PIPE_RECHECK: Duration = Duration::from_millis(2);

pub(crate) struct Session {
    sender: Option<mpsc::Sender<Job>>,
    owner: Option<JoinHandle<()>>,
    stopping: Arc<AtomicBool>,
    program: PathBuf,
    budget: Duration,
}

impl Session {
    pub(crate) fn new(config: &Config) -> Self {
        let program = std::env::var_os("RPTADV_SHERPA_WORKER")
            .map_or_else(|| PathBuf::from(WORKER), PathBuf::from);
        let (sender, requests) = mpsc::channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let program_for_owner = program.clone();
        let stopping_for_owner = Arc::clone(&stopping);
        let reaper = config.child_reaper;
        let owner = thread::Builder::new()
            .name("rpt-sherpa-owner".into())
            .spawn(move || {
                let mut worker = None;
                let mut incompatible = None;
                for job in requests {
                    let result = synthesize(
                        &job,
                        &mut worker,
                        &mut incompatible,
                        &program_for_owner,
                        Path::new(AMY),
                        reaper,
                        &stopping_for_owner,
                    );
                    let _ = job.send(Response::Finished(result), &stopping_for_owner);
                }
            })
            .ok();
        Self {
            sender: Some(sender),
            owner,
            stopping,
            program,
            // The first native load can take 30 seconds on a throttled Raspberry Pi.
            budget: config.process_timeout.max(Duration::from_secs(90)),
        }
    }

    pub(crate) fn open(
        &self,
        model: &Path,
        text: &str,
        speed: u32,
        level: i32,
    ) -> Result<Stream, MediaError> {
        if !self.program.is_file() {
            return Err(MediaError::Unavailable);
        }
        let (output, input) = mpsc::sync_channel(2);
        let cancelled = Arc::new(AtomicBool::new(false));
        let job = Job {
            model: model.to_owned(),
            text: text.to_owned(),
            speed,
            idle: process::is_background(),
            deadline: Instant::now() + self.budget,
            cancelled: Arc::clone(&cancelled),
            output,
        };
        self.sender
            .as_ref()
            .ok_or(MediaError::Io)?
            .send(job)
            .map_err(|_| MediaError::Io)?;
        Ok(Stream {
            input,
            cancelled,
            gain: 10_f32.powf(level as f32 / 20.0),
            clip: Vec::new(),
            position: 0,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.sender.take();
        if let Some(owner) = self.owner.take() {
            let _ = owner.join();
        }
    }
}

struct Job {
    model: PathBuf,
    text: String,
    speed: u32,
    idle: bool,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    output: SyncSender<Response>,
}

impl Job {
    fn check(&self, stopping: &AtomicBool, in_flight: bool) -> Result<(), MediaError> {
        // A submitted idle fragment still owns a response on the worker pipe.
        // Drain it at idle priority before handing the model to foreground.
        if stopping.load(Ordering::Acquire)
            || (!(self.idle && in_flight) && self.cancelled.load(Ordering::Acquire))
        {
            return Err(MediaError::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(MediaError::TimedOut);
        }
        Ok(())
    }

    fn send(&self, mut response: Response, stopping: &AtomicBool) -> Result<(), MediaError> {
        loop {
            // A timed-out producer must still deliver its terminal status.
            if stopping.load(Ordering::Acquire) {
                return Err(MediaError::Cancelled);
            }
            if self.cancelled.load(Ordering::Acquire) {
                return if self.idle {
                    Ok(())
                } else {
                    Err(MediaError::Cancelled)
                };
            }
            match self.output.try_send(response) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(value)) => {
                    response = value;
                    thread::sleep(PIPE_RECHECK);
                }
                Err(TrySendError::Disconnected(_)) if self.idle => return Ok(()),
                Err(TrySendError::Disconnected(_)) => return Err(MediaError::Cancelled),
            }
        }
    }
}

fn synthesize(
    job: &Job,
    worker: &mut Option<Worker>,
    incompatible: &mut Option<VoiceStamp>,
    program: &Path,
    amy: &Path,
    reaper: Option<crate::ChildReaper>,
    stopping: &AtomicBool,
) -> Result<(), MediaError> {
    job.check(stopping, false)?;
    let requested = installed_voice(&job.model);
    let stamp = VoiceStamp::read(&requested);
    let probe = job
        .model
        .file_name()
        .is_some_and(|name| name == "voice.part.onnx");
    let same = incompatible
        .as_ref()
        .is_some_and(|excluded| excluded == &stamp);
    // A trial model is never recorded as an incompatible installed voice.
    let selected = if same { amy } else { requested.as_ref() };
    let mut prepare = |model: &Path| {
        job.check(stopping, false)?;
        if worker.is_none() {
            *worker = Some(Worker::start(program, reaper)?);
        }
        job.check(stopping, false)?;
        let result = worker.as_mut().unwrap().render(model, job, stopping);
        if !matches!(result, Ok(WorkerReply::Synthesized)) {
            worker.take();
        }
        result
    };
    let reply = match prepare(selected)? {
        // A missing worker, broken pipe or malformed result says nothing
        // about voice compatibility, so it must not persist a fallback.
        WorkerReply::ModelRejected if !probe && selected != amy && amy.is_file() => {
            *incompatible = Some(stamp);
            prepare(amy)?
        }
        reply => reply,
    };
    match reply {
        WorkerReply::Synthesized => Ok(()),
        WorkerReply::ModelRejected => Err(MediaError::Unavailable),
    }
}

fn installed_voice(model: &Path) -> Cow<'_, Path> {
    if model.components().count() != 1 || model.is_file() {
        return Cow::Borrowed(model);
    }
    [
        "/opt/rpt-advanced-tts/voices",
        "/usr/lib/piper-tts/voices",
        "/usr/share/piper-voices",
    ]
    .into_iter()
    .map(|root| Path::new(root).join(model))
    .find(|candidate| candidate.is_file())
    .map_or(Cow::Borrowed(model), Cow::Owned)
}

#[derive(PartialEq, Eq)]
struct VoiceStamp {
    model: PathBuf,
    version: Option<(u64, std::time::SystemTime)>,
    sidecar: Option<(u64, std::time::SystemTime)>,
}

impl VoiceStamp {
    fn read(model: &Path) -> Self {
        let stamp = |path: &Path| {
            let file = path.metadata().ok()?;
            Some((file.len(), file.modified().ok()?))
        };
        Self {
            model: model.into(),
            version: stamp(model),
            sidecar: stamp(&model.with_extension("onnx.json")),
        }
    }
}

enum WorkerReply {
    Synthesized,
    ModelRejected,
}

struct Worker {
    // Drop the process before dropping its pipes.
    _process: PidFd,
    input: ChildStdin,
    output: ChildStdout,
}

impl Worker {
    fn start(program: &Path, reaper: Option<crate::ChildReaper>) -> Result<Self, MediaError> {
        Self::start_with_child_descriptor(program, reaper, claim_child_descriptor)
    }

    fn start_with_child_descriptor(
        program: &Path,
        reaper: Option<crate::ChildReaper>,
        claim: impl FnOnce(u32) -> io::Result<OwnedFd>,
    ) -> Result<Self, MediaError> {
        let guard = ReaperGuard::acquire(reaper);
        let mut command = Command::new(program);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        process::prepare_child_scheduler(&mut command);
        let mut child = command.spawn().map_err(process::io_error)?;
        let Ok(fd) = claim(child.id()) else {
            reap_process(&mut child);
            return Err(MediaError::Io);
        };
        let process = PidFd { fd, reaper };
        drop(guard);
        let input = child.stdin.take().ok_or(MediaError::Io)?;
        let output = child.stdout.take().ok_or(MediaError::Io)?;
        set_nonblocking(&input).map_err(process::io_error)?;
        set_nonblocking(&output).map_err(process::io_error)?;
        Ok(Self {
            _process: process,
            input,
            output,
        })
    }

    fn render(
        &mut self,
        model: &Path,
        job: &Job,
        stopping: &AtomicBool,
    ) -> Result<WorkerReply, MediaError> {
        let model = model.to_str().ok_or(MediaError::InvalidRequest)?;
        let mut request = serde_json::to_vec(&serde_json::json!({
            "model": model, "text": job.text, "speed": job.speed, "idle": job.idle
        }))
        .map_err(|_| MediaError::InvalidRequest)?;
        request.push(b'\n');
        let mut sent = 0;
        while sent < request.len() {
            sent += retry(job, stopping, || self.input.write(&request[sent..]))?;
        }

        let mut read_int = |bytes: &mut [u8]| {
            let mut offset = 0;
            while offset < bytes.len() {
                offset += retry(job, stopping, || self.output.read(&mut bytes[offset..]))?;
            }
            Ok::<_, MediaError>(())
        };
        let mut bytes = [0; 4];
        read_int(&mut bytes)?;
        let rate = u32::from_le_bytes(bytes);
        if rate == 0 {
            return Ok(WorkerReply::ModelRejected);
        }
        if !(8_000..=192_000).contains(&rate) {
            return Err(MediaError::InvalidOutput);
        }
        let mut started = false;
        loop {
            read_int(&mut bytes)?;
            let count = u32::from_le_bytes(bytes);
            if count == 0 {
                return if started {
                    Ok(WorkerReply::Synthesized)
                } else {
                    Err(MediaError::InvalidOutput)
                };
            }
            if count > 1024 {
                return Err(MediaError::InvalidOutput);
            }
            let mut decoded = [0; 1024 * 4];
            read_int(&mut decoded[..count as usize * 4])?;
            let frames: Vec<_> = decoded[..count as usize * 4]
                .chunks_exact(4)
                .map(|value| f32::from_le_bytes(value.try_into().unwrap()))
                .collect();
            if frames
                .iter()
                .any(|value| !value.is_finite() || value.abs() > 1.0)
            {
                return Err(MediaError::InvalidOutput);
            }
            if !started {
                job.send(Response::Rate(rate), stopping)?;
                started = true;
            }
            job.send(Response::Audio(frames), stopping)?;
        }
    }
}

fn retry(
    job: &Job,
    stopping: &AtomicBool,
    mut operation: impl FnMut() -> io::Result<usize>,
) -> Result<usize, MediaError> {
    loop {
        job.check(stopping, true)?;
        match operation() {
            Ok(0) => return Err(MediaError::ProcessFailed),
            Ok(size) => return Ok(size),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(PIPE_RECHECK),
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                return Err(MediaError::ProcessFailed);
            }
            Err(error) => return Err(process::io_error(error)),
        }
    }
}

struct PidFd {
    fd: OwnedFd,
    reaper: Option<crate::ChildReaper>,
}

impl Drop for PidFd {
    fn drop(&mut self) {
        let _guard = ReaperGuard::acquire(self.reaper);
        // SAFETY: a pidfd refers to the exact original child after any PID reuse.
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.fd.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0u32,
            );
        }
        let _ = wait_pidfd(&self.fd, libc::WEXITED);
    }
}

/// The caller suspends any other child reaper until the descriptor is validated.
fn claim_child_descriptor(pid: u32) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open borrows the numeric pid and creates a new descriptor.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful pidfd_open returns a fresh owned file descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    wait_pidfd(&fd, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT)?;
    Ok(fd)
}

fn wait_pidfd(fd: &OwnedFd, flags: libc::c_int) -> io::Result<()> {
    retry_interrupted(|| {
        let mut status = MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: waitid writes into local status storage, using the owned descriptor.
        if unsafe {
            libc::waitid(
                libc::P_PIDFD,
                fd.as_raw_fd() as libc::id_t,
                status.as_mut_ptr(),
                flags,
            )
        } == 0
        {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    })
}

enum Response {
    Rate(u32),
    Audio(Vec<f32>),
    Finished(Result<(), MediaError>),
}

pub(crate) struct Stream {
    input: Receiver<Response>,
    cancelled: Arc<AtomicBool>,
    gain: f32,
    clip: Vec<f32>,
    position: usize,
}

impl Stream {
    pub(crate) fn step(&mut self, output: &mut [MaybeUninit<f32>]) -> Result<RawStep, MediaError> {
        if self.position == self.clip.len() {
            match self.input.try_recv() {
                Ok(Response::Rate(rate)) => {
                    return Ok(RawStep {
                        kind: STEP_FORMAT_READY,
                        sample_rate_hz: rate,
                        ..RawStep::default()
                    });
                }
                Ok(Response::Audio(samples)) => {
                    self.clip = samples;
                    self.position = 0;
                }
                Ok(Response::Finished(result)) => {
                    return result.map(|()| RawStep {
                        kind: STEP_EOF,
                        ..RawStep::default()
                    });
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(RawStep::default()),
                Err(mpsc::TryRecvError::Disconnected) => return Err(MediaError::ProcessFailed),
            }
        }
        let count = (self.clip.len() - self.position).min(output.len());
        for (target, sample) in output
            .iter_mut()
            .zip(&self.clip[self.position..self.position + count])
        {
            target.write(sample * self.gain);
        }
        self.position += count;
        Ok(RawStep {
            kind: STEP_SAMPLES,
            samples: count,
            ..RawStep::default()
        })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, sync::atomic::AtomicUsize};

    #[test]
    fn a_failed_worker_thread_leaves_the_session_unavailable() {
        let (sender, receiver) = mpsc::channel();
        drop(receiver);
        let mut session = Session {
            sender: Some(sender),
            owner: None,
            stopping: Arc::new(AtomicBool::new(false)),
            program: "Cargo.toml".into(),
            budget: Duration::from_secs(5),
        };
        assert!(matches!(
            session.open(Path::new("voice.onnx"), "ready", 100, 0),
            Err(MediaError::Io)
        ));
        session.program = PathBuf::from(".");
        assert!(matches!(
            session.open(Path::new("voice.onnx"), "ready", 100, 0),
            Err(MediaError::Unavailable)
        ));
    }

    #[test]
    fn a_rejected_child_descriptor_reaps_under_one_host_guard() {
        static DEPTH: AtomicUsize = AtomicUsize::new(0);
        static MAX_DEPTH: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn acquire() {
            let depth = DEPTH.fetch_add(1, Ordering::Relaxed) + 1;
            MAX_DEPTH.fetch_max(depth, Ordering::Relaxed);
        }
        extern "C" fn release() {
            DEPTH.fetch_sub(1, Ordering::Relaxed);
        }

        assert_eq!(
            claim_child_descriptor(u32::MAX).unwrap_err().raw_os_error(),
            Some(libc::EINVAL)
        );
        assert_eq!(
            claim_child_descriptor(std::process::id())
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ECHILD)
        );
        let mut pid = None;
        let result = Worker::start_with_child_descriptor(
            Path::new("/bin/cat"),
            Some(crate::ChildReaper { acquire, release }),
            |child| {
                pid = Some(child);
                claim_child_descriptor(std::process::id())
            },
        );
        assert!(matches!(result, Err(MediaError::Io)));
        assert!(!Path::new("/proc").join(pid.unwrap().to_string()).exists());
        assert_eq!(DEPTH.load(Ordering::Relaxed), 0);
        assert_eq!(MAX_DEPTH.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn pipe_retries_transient_errors_and_observes_terminal_failures() {
        let (output, _) = mpsc::sync_channel(1);
        let mut job = Job {
            model: "voice.onnx".into(),
            text: "pipe test".into(),
            speed: 100,
            idle: false,
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled: Arc::new(AtomicBool::new(false)),
            output,
        };
        let stopping = AtomicBool::new(false);
        let mut results = [
            Err(io::Error::from(io::ErrorKind::Interrupted)),
            Err(io::Error::from(io::ErrorKind::WouldBlock)),
            Ok(4),
        ]
        .into_iter();
        assert_eq!(retry(&job, &stopping, || results.next().unwrap()), Ok(4));
        assert!(results.next().is_none());
        for (failure, expected) in [
            (io::ErrorKind::BrokenPipe, MediaError::ProcessFailed),
            (io::ErrorKind::PermissionDenied, MediaError::Io),
        ] {
            assert_eq!(
                retry(&job, &stopping, || Err(io::Error::from(failure))),
                Err(expected),
            );
        }
        assert_eq!(
            job.send(Response::Finished(Ok(())), &stopping),
            Err(MediaError::Cancelled),
        );
        job.cancelled.store(true, Ordering::Release);
        assert_eq!(
            job.send(Response::Finished(Ok(())), &stopping),
            Err(MediaError::Cancelled),
        );
        job.idle = true;
        assert_eq!(job.send(Response::Finished(Ok(())), &stopping), Ok(()));
        assert_eq!(job.check(&stopping, false), Err(MediaError::Cancelled));
        assert_eq!(job.check(&stopping, true), Ok(()));
        job.cancelled.store(false, Ordering::Release);
        assert_eq!(job.send(Response::Finished(Ok(())), &stopping), Ok(()));
        job.deadline = Instant::now();
        assert_eq!(
            retry(&job, &stopping, || panic!("read after deadline")),
            Err(MediaError::TimedOut),
        );
        stopping.store(true, Ordering::Release);
        assert_eq!(job.check(&stopping, true), Err(MediaError::Cancelled));
        assert_eq!(
            job.send(Response::Finished(Ok(())), &stopping),
            Err(MediaError::Cancelled),
        );
    }

    #[test]
    fn stream_retains_partial_output_and_reports_a_lost_worker() {
        let (output, input) = mpsc::sync_channel(2);
        let mut stream = Stream {
            input,
            cancelled: Arc::new(AtomicBool::new(false)),
            gain: 0.5,
            clip: Vec::new(),
            position: 0,
        };
        let mut samples = [MaybeUninit::uninit(); 1];
        assert_eq!(stream.step(&mut samples), Ok(RawStep::default()));
        assert!(output.send(Response::Rate(16_000)).is_ok());
        assert!(output.send(Response::Audio(vec![0.5, -0.25])).is_ok());
        assert_eq!(
            stream.step(&mut samples),
            Ok(RawStep {
                kind: STEP_FORMAT_READY,
                sample_rate_hz: 16_000,
                ..RawStep::default()
            })
        );
        drop(output);
        for expected in [0.25, -0.125] {
            assert_eq!(
                stream.step(&mut samples),
                Ok(RawStep {
                    kind: STEP_SAMPLES,
                    samples: 1,
                    ..RawStep::default()
                })
            );
            // SAFETY: the successful step returned one sample.
            assert_eq!(unsafe { samples[0].assume_init() }, expected);
        }
        assert_eq!(stream.step(&mut samples), Err(MediaError::ProcessFailed));
    }

    #[test]
    fn selected_voice_path_survives_an_empty_installed_inventory() {
        let existing = Path::new("Cargo.toml");
        assert!(existing.is_file());
        assert_eq!(installed_voice(existing).as_ref(), existing);
        let missing = Path::new("rptadv-test-no-installed-voice.onnx");
        assert!(!missing.is_file());
        assert_eq!(installed_voice(missing).as_ref(), missing);
    }

    #[test]
    fn worker_distinguishes_model_rejection_from_transient_failure() {
        let directory =
            std::env::temp_dir().join(format!("rpt-sherpa-rejection-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let program = directory.join("worker");
        fs::write(
            &program,
            r#"#!/usr/bin/env python3
import json, os, pathlib, struct, sys
trace = pathlib.Path(__file__).with_name("requests")
for line in sys.stdin:
    request = json.loads(line)
    model = pathlib.Path(request["model"])
    text = request["text"]
    with trace.open("a") as requests:
        print(model.name, os.getpid(), file=requests)
    if model.name == "fallback.onnx":
        reply = struct.pack("<IIfI", 16000, 1, .25, 0) if model.is_file() else struct.pack("<I", 0)
    elif text == "crash":
        sys.exit(1)
    elif text == "no frames":
        reply = struct.pack("<II", 16000, 0)
    elif text == "oversized block":
        reply = struct.pack("<II", 16000, 1025)
    elif text == "nonfinite frame":
        reply = struct.pack("<IIf", 16000, 1, float("nan"))
    elif text == "overload":
        reply = struct.pack("<IIf", 16000, 1, 1.125)
    elif model.is_file() and model.read_bytes() == b"repaired model":
        reply = struct.pack("<IIfI", 16000, 1, .5, 0)
    else:
        reply = struct.pack("<I", 0 if text == "incompatible" else 1)
    sys.stdout.buffer.write(reply)
    sys.stdout.buffer.flush()
"#,
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let stopping = AtomicBool::new(false);
        let amy = directory.join("fallback.onnx");
        fs::write(&amy, []).unwrap();
        let voice = directory.join("voice.onnx");
        let sidecar = voice.with_extension("onnx.json");
        fs::write(&voice, b"original").unwrap();
        fs::write(&sidecar, b"{}").unwrap();
        let run =
            |program: &Path,
             model: &str,
             text: &str,
             (worker, incompatible): &mut (Option<Worker>, Option<VoiceStamp>)| {
                let (output, response) = mpsc::sync_channel(3);
                let job = Job {
                    model: directory.join(model),
                    text: text.into(),
                    speed: 100,
                    idle: false,
                    deadline: Instant::now() + Duration::from_secs(5),
                    cancelled: Arc::new(AtomicBool::new(false)),
                    output,
                };
                let result = synthesize(&job, worker, incompatible, program, &amy, None, &stopping);
                let audio = response.try_iter().find_map(|reply| match reply {
                    Response::Audio(samples) => Some(samples),
                    _ => None,
                });
                (result, incompatible.is_some(), audio)
            };
        let mut resident = (None, None);
        let mut request_voice = || run(&program, "voice.onnx", "incompatible", &mut resident);
        let fallback = (Ok(()), true, Some(vec![0.25]));
        assert_eq!(request_voice(), fallback);
        assert_eq!(request_voice(), fallback);
        fs::write(&sidecar, br#"{"audio":{"sample_rate":16000}}"#).unwrap();
        assert_eq!(request_voice(), fallback);
        fs::write(&voice, b"repaired model").unwrap();
        let (result, _, audio) = request_voice();
        assert_eq!((result, audio), (Ok(()), Some(vec![0.5])));
        drop(resident);

        let trace = fs::read_to_string(directory.join("requests")).unwrap();
        let (models, pids): (Vec<_>, Vec<_>) = trace
            .lines()
            .map(|line| line.split_once(' ').unwrap())
            .unzip();
        assert_eq!(
            models,
            [
                "voice.onnx",
                "fallback.onnx",
                "fallback.onnx",
                "voice.onnx",
                "fallback.onnx",
                "voice.onnx"
            ]
        );
        assert_eq!(pids[1], pids[2], "cached fallback replaced a live worker");

        fs::write(&voice, b"original").unwrap();
        let fresh = |program, model, text| run(program, model, text, &mut (None, None));
        assert_eq!(
            fresh(&program, "voice.part.onnx", "incompatible"),
            (Err(MediaError::Unavailable), false, None)
        );
        assert_eq!(
            fresh(&program, "voice.onnx", "crash"),
            (Err(MediaError::ProcessFailed), false, None)
        );
        for malformed in [
            "bad format",
            "no frames",
            "oversized block",
            "nonfinite frame",
            "overload",
        ] {
            assert_eq!(
                fresh(&program, "voice.onnx", malformed),
                (Err(MediaError::InvalidOutput), false, None),
                "{malformed} must not be cached as a model failure"
            );
        }
        let missing_worker = directory.join("missing-worker");
        assert_eq!(
            fresh(&missing_worker, "voice.onnx", "incompatible"),
            (Err(MediaError::Unavailable), false, None)
        );
        let mut resident = (None, None);
        assert_eq!(
            run(&program, "voice.onnx", "incompatible", &mut resident),
            fallback
        );
        fs::remove_file(&amy).unwrap();
        assert_eq!(
            run(&program, "voice.onnx", "incompatible", &mut resident),
            (Err(MediaError::Unavailable), true, None)
        );
        assert_eq!(
            fresh(&program, "voice.onnx", "incompatible"),
            (Err(MediaError::Unavailable), false, None)
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn cancelled_warmup_leaves_the_worker_for_playback() {
        let directory =
            std::env::temp_dir().join(format!("rpt-sherpa-handoff-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let program = directory.join("worker");
        fs::write(
            &program,
            r#"#!/usr/bin/env python3
import json, os, pathlib, struct, sys, time
root = pathlib.Path(sys.argv[0]).parent
for line in sys.stdin:
    job = json.loads(line)
    marker = root / ("warm-pid" if job["idle"] else "playback-pid")
    marker.write_text(str(os.getpid()))
    if job["idle"]:
        while not (root / "cancelled").exists():
            time.sleep(.001)
    sys.stdout.buffer.write(struct.pack("<IIfI", 16000, 1, .25, 0))
    sys.stdout.buffer.flush()
"#,
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let fixture = |idle| {
            let (output, response) = mpsc::sync_channel(3);
            (
                Job {
                    model: directory.join("voice.onnx"),
                    text: "warmable speech".into(),
                    speed: 100,
                    idle,
                    deadline: Instant::now() + Duration::from_secs(5),
                    cancelled: Arc::new(AtomicBool::new(false)),
                    output,
                },
                response,
            )
        };
        let (warm, warm_output) = fixture(true);
        let (playback, playback_output) = fixture(false);
        let stopping = AtomicBool::new(false);
        let mut worker = None;
        let mut incompatible = None;
        thread::scope(|scope| {
            scope.spawn(|| {
                let marker = directory.join("warm-pid");
                while !marker.exists() {
                    assert!(Instant::now() < warm.deadline);
                    thread::sleep(PIPE_RECHECK);
                }
                warm.cancelled.store(true, Ordering::Release);
                drop(warm_output);
                fs::write(directory.join("cancelled"), []).unwrap();
            });
            let _ = synthesize(
                &warm,
                &mut worker,
                &mut incompatible,
                &program,
                Path::new(AMY),
                None,
                &stopping,
            );
            synthesize(
                &playback,
                &mut worker,
                &mut incompatible,
                &program,
                Path::new(AMY),
                None,
                &stopping,
            )
            .unwrap();
        });
        drop(worker);
        let warm_pid = fs::read(directory.join("warm-pid")).unwrap();
        let playback_pid = fs::read(directory.join("playback-pid")).unwrap();
        fs::remove_dir_all(&directory).unwrap();
        assert_eq!(warm_pid, playback_pid);
        assert!(matches!(
            playback_output.recv().unwrap(),
            Response::Rate(16000)
        ));
        assert!(
            matches!(playback_output.recv().unwrap(), Response::Audio(samples) if samples == [0.25])
        );
    }
}

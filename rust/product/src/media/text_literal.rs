//! One acknowledged local selector per admitted message. No path crosses the job channel.
use super::{Job, MediaError, Origin, Source, SpeechSource, State, TextExecutor, relay};
use crate::media::speech_control::{ENDPOINT, Permit};
use rpt_advanced_core::config::resources::generation::RuntimeConfiguration;
use rptadv_media_ipc::{OnAirScope, PCM_CHUNK, PcmReader, Speech, prepare_on_air_stream};
use std::{
    future::{Future, poll_fn},
    io,
    path::Path,
    sync::Arc,
    task::Poll,
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;
use uuid::Uuid;
use zeroize::Zeroizing;

pub(super) type Offer = (OnAirScope, Uuid, Permit);

impl TextExecutor {
    /// Install the exact Core configuration before starting its text producers.
    /// The control pump must independently acknowledge that same object.
    pub(crate) fn bind_configuration(&mut self, configuration: Option<&Arc<RuntimeConfiguration>>) {
        self.configuration = configuration.cloned();
    }

    pub(super) fn select_voice(&self, origin: &Origin, speech: &SpeechSource) -> Option<Offer> {
        let mut client = self.speech.clone();
        let (set, _) = client.acknowledged(self.configuration.as_ref()?)?;
        client.offer(set.origin(origin.port?)?, &speech.model)
    }
}

/// Give each existing worker its own reactor so a full ring cannot block another origin.
pub(super) fn producer() -> Result<impl Fn(&State, &Job) -> Result<(), MediaError>, MediaError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| MediaError::Io)?;
    Ok(move |state: &State, job: &Job| {
        issue(state, job, |scope, model, request, budget, withdrawn| {
            let path = Path::new(ENDPOINT);
            let pending = prepare_on_air_stream(path, scope, model, request, budget);
            let stream = runtime.block_on(checked(pending, withdrawn))?;
            Ok(Reader(&runtime, stream))
        })
    })
}

pub(super) fn issue<S: Source>(
    state: &State,
    job: &Job,
    open: impl FnOnce(OnAirScope, Uuid, Speech, Duration, &dyn Fn() -> bool) -> Result<S, MediaError>,
) -> Result<(), MediaError> {
    let (scope, model, permit) = job.offer.as_ref().ok_or(MediaError::Unavailable)?;
    let deadline = Instant::now() + Duration::from_millis(u64::from(state.timeout_ms));
    let cancelled = || job.cancelled(state, deadline);
    let withdrawn = || cancelled() || !permit.current();
    if withdrawn() {
        return Err(MediaError::Cancelled);
    }
    let _foreground = state.activity.begin();
    let request = Speech {
        text: Zeroizing::new(job.text().to_owned()),
        speed_percent: job.speech.speed_percent,
        level_db: job.speech.level_db,
        prewarm: false,
        literal: true,
        valid_from: None,
    };
    let budget = deadline.saturating_duration_since(Instant::now());
    let stream = open(*scope, *model, request, budget, &withdrawn)?;
    relay(job, stream, cancelled, || permit.current())
}

struct Reader<'a>(&'a Runtime, PcmReader);

impl Source for Reader<'_> {
    fn rate(&self) -> u32 {
        self.1.rate()
    }

    fn read(
        &mut self,
        chunk: &mut [f32; PCM_CHUNK],
        cancelled: &impl Fn() -> bool,
    ) -> Result<usize, MediaError> {
        self.0
            .block_on(checked(self.1.read(chunk), cancelled))
            .map(Option::unwrap_or_default)
    }
}

// Poll a single outstanding read through short waits. A silent peer must not
// hold a retired origin until the process deadline or cause that read to restart.
async fn checked<T>(
    operation: impl Future<Output = io::Result<T>>,
    cancelled: &dyn Fn() -> bool,
) -> Result<T, MediaError> {
    let mut operation = std::pin::pin!(operation);
    loop {
        tokio::select! {
            biased;
            result = poll_fn(|cx| {
                if cancelled() {
                    return Poll::Ready(Err(MediaError::Cancelled));
                }
                match operation.as_mut().poll(cx) {
                    Poll::Pending => Poll::Pending,
                    Poll::Ready(_) if cancelled() => Poll::Ready(Err(MediaError::Cancelled)),
                    Poll::Ready(result) => Poll::Ready(result.map_err(|error| match error.kind() {
                        io::ErrorKind::Other => MediaError::ProcessFailed,
                        io::ErrorKind::InvalidData => MediaError::InvalidOutput,
                        _ => MediaError::Io,
                    })),
                }
            }) => return result,
            _ = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
    }
}

#[cfg(test)]
#[path = "text_literal_tests.rs"]
mod tests;

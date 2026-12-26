//! Ordinary authored file transport, owned by the existing station producer.

use super::{Cancellation, JobControl, Lifecycle, lifecycle, yield_visit};
use crate::media::speech_control;
use rpt_advanced_core::{media::MediaError, runtime::OrdinaryMediaAuthority};
use rptadv_media_ipc::{Identity, Input, PCM_CHUNK, PcmReader, prepare_stream};
use std::{
    future::{Future, poll_fn},
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    task::Poll,
    time::Duration,
};

pub(super) struct Route {
    authority: OrdinaryMediaAuthority,
    identity: Identity,
    budget: Duration,
    speech: speech_control::Client,
    #[cfg(test)]
    peer: Option<crate::media::OrdinaryFilePeer>,
}

impl Route {
    pub(super) fn new(
        authority: OrdinaryMediaAuthority,
        timeout_ms: u32,
        speech: speech_control::Client,
    ) -> Self {
        Self {
            identity: Identity {
                station: authority.port().uuid(),
                catalog: authority.initialize_catalog_correlation(uuid::Uuid::new_v4),
            },
            authority,
            budget: Duration::from_millis(u64::from(timeout_ms)),
            speech,
            #[cfg(test)]
            peer: None,
        }
    }

    #[cfg(test)]
    pub(super) fn set_peer(&mut self, peer: Option<crate::media::OrdinaryFilePeer>) {
        self.peer = peer;
    }

    pub(super) fn active(&self, cancel: &Cancellation<'_>) -> bool {
        self.authority.admits_new_work()
            && !cancel
                .control
                .is_cancelled(cancel.stopping, cancel.generation)
    }

    /// Uploads use the same sealed byte format as validation, this time
    /// under the actual playback grant for the current station and catalog.
    pub(super) async fn upload(
        &self,
        upload: &rpt_advanced_core::media::UploadedSound,
        cancel: &Cancellation<'_>,
        gain: f32,
    ) -> Result<rpt_advanced_core::media::PreparedAudio, MediaError> {
        let (rate, mut pcm) = checked(
            || self.active(cancel),
            crate::media::upload::prepare(
                #[cfg(test)]
                self.peer.as_ref(),
                self.identity,
                upload,
                self.budget,
            ),
        )
        .await?
        .ok_or(MediaError::InvalidOutput)?;
        for sample in pcm.iter_mut() {
            *sample *= gain;
        }
        rpt_advanced_core::media::PreparedAudio::new(rate, std::mem::take(&mut *pcm))
    }

    /// Receive the whole composed clip before queuing its first sample. The
    /// provider uses only the opaque selection from the acknowledged snapshot.
    pub(super) async fn speech(
        &self,
        source: &rpt_advanced_core::media::SpeechSource,
        cancel: &Cancellation<'_>,
        gain: f32,
        has_fallback: bool,
    ) -> Result<
        (
            rpt_advanced_core::media::PreparedAudio,
            speech_control::Permit,
        ),
        MediaError,
    > {
        let started = tokio::time::Instant::now();
        let offer = self
            .speech
            .foreground_offer(&self.authority, &source.model, has_fallback);
        let (scope, model, permit) = checked(|| self.active(cancel), async {
            Ok(tokio::time::timeout(self.budget, offer)
                .await
                .ok()
                .flatten())
        })
        .await?
        .ok_or(MediaError::Unavailable)?;
        // Startup and synthesis share one deadline. Never restart an admitted job.
        let remaining = self
            .budget
            .checked_sub(started.elapsed())
            .filter(|left| !left.is_zero())
            .ok_or(MediaError::Unavailable)?;
        let request = rptadv_media_ipc::Speech {
            text: zeroize::Zeroizing::new(source.text.clone()),
            speed_percent: source.speed_percent,
            level_db: source.level_db,
            prewarm: false,
            literal: false,
            valid_from: None,
        };
        let reply = checked_speech(
            || self.active(cancel),
            || permit.current(),
            rptadv_media_ipc::prepare_on_air(
                Path::new(speech_control::ENDPOINT),
                scope,
                model,
                request,
                remaining,
            ),
        )
        .await?;
        received_speech(reply, permit, gain)
    }

    pub(super) async fn open(
        self: &Arc<Self>,
        path: &Path,
        control: &Arc<JobControl>,
        stopping: &Arc<AtomicBool>,
        generation: u64,
        life: &Lifecycle,
    ) -> Result<Stream, MediaError> {
        let cancel = Cancellation {
            control,
            stopping,
            generation,
        };
        if !self.active(&cancel) {
            return Err(MediaError::Cancelled);
        }
        let ticket = life.submit(lifecycle::Request {
            input: lifecycle::Input::OrdinaryFile(path.to_owned()),
            control: Arc::clone(control),
            station: Arc::clone(stopping),
            generation,
        })?;
        let (file, expected_uid) = self.await_file(&cancel, ticket).await?;

        // The installed account is resolved independently of the socket. A test
        // may supply its known fixture account and address, never a second connection.
        let (socket, uid) = (Path::new(crate::media::upload::SOCKET), expected_uid);
        #[cfg(test)]
        let (socket, uid) = self
            .peer
            .as_ref()
            .map_or((socket, uid), |peer| (peer.path.as_path(), Ok(peer.uid)));
        let reader = checked(
            || self.active(&cancel),
            prepare_stream(
                socket,
                uid?,
                self.identity,
                Input::OrdinaryFile(file),
                self.budget,
            ),
        )
        .await?;
        #[cfg(test)]
        if let Some(peer) = &self.peer {
            peer.source_rate
                .store(reader.rate(), std::sync::atomic::Ordering::Release);
        }
        Ok(Stream {
            route: Arc::clone(self),
            reader,
        })
    }

    /// Keep admission current while the existing lifecycle worker opens the file.
    async fn await_file(
        &self,
        cancel: &Cancellation<'_>,
        mut ticket: lifecycle::Ticket,
    ) -> Result<(std::fs::File, Result<u32, MediaError>), MediaError> {
        loop {
            if !self.active(cancel) {
                return Err(MediaError::Cancelled);
            }
            if ticket.take_ready()? {
                return match ticket.stream.take().ok_or(MediaError::Io)? {
                    lifecycle::Opened::OrdinaryFile(file, uid) => Ok((file, uid)),
                    #[cfg(test)]
                    _ => Err(MediaError::Io),
                };
            }
            yield_visit().await;
        }
    }
}

fn received_speech(
    reply: rptadv_media_ipc::Audio,
    permit: speech_control::Permit,
    gain: f32,
) -> Result<
    (
        rpt_advanced_core::media::PreparedAudio,
        speech_control::Permit,
    ),
    MediaError,
> {
    let rate = reply.rate;
    let mut pcm = reply.read().map_err(|_| MediaError::InvalidOutput)?;
    for sample in pcm.iter_mut() {
        *sample *= gain;
    }
    let audio = rpt_advanced_core::media::PreparedAudio::new(rate, std::mem::take(&mut *pcm))?;
    if !permit.current() {
        return Err(MediaError::Cancelled);
    }
    Ok((audio, permit))
}

async fn checked_speech<T>(
    active: impl Fn() -> bool,
    current: impl Fn() -> bool,
    future: impl Future<Output = std::io::Result<Option<T>>>,
) -> Result<T, MediaError> {
    // A later acknowledgment cannot renew this in-flight request.
    checked(|| active() && current(), future)
        .await?
        .ok_or(MediaError::InvalidOutput)
}

/// Fence actual future polling as well as admission of completed read results.
/// Dropping an in-flight ordinary future also drops its channel.
async fn checked<T>(
    active: impl Fn() -> bool,
    future: impl Future<Output = std::io::Result<T>>,
) -> Result<T, MediaError> {
    let mut future = std::pin::pin!(future);
    poll_fn(|cx| {
        if !active() {
            return Poll::Ready(Err(MediaError::Cancelled));
        }
        match future.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(_) if !active() => Poll::Ready(Err(MediaError::Cancelled)),
            Poll::Ready(result) => Poll::Ready(result.map_err(|_| MediaError::Io)),
        }
    })
    .await
}

pub(super) struct Stream {
    route: Arc<Route>,
    reader: PcmReader,
}

impl Stream {
    pub(super) fn rate(&self) -> u32 {
        self.reader.rate()
    }

    pub(super) fn admission(&self) -> Arc<Route> {
        Arc::clone(&self.route)
    }

    pub(super) async fn read(
        &mut self,
        output: &mut [f32; PCM_CHUNK],
        cancel: &Cancellation<'_>,
    ) -> Result<usize, MediaError> {
        checked(|| self.route.active(cancel), self.reader.read(output))
            .await
            .map(|count| count.unwrap_or(0))
    }
}

#[cfg(test)]
#[path = "ordinary_tests.rs"]
mod tests;

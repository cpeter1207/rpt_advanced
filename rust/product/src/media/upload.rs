//! Decode and validate uploaded Message Part audio through the selected file provider.

use super::NativeMediaPreparer;
#[cfg(test)]
use super::raw_cancellation;
#[cfg(test)]
use rpt_advanced_core::media::Cancellation;
#[cfg(any(test, target_os = "linux"))]
use rpt_advanced_core::media::MediaError;
use rpt_advanced_core::{
    config::{ConfigError, resources::generation::RuntimeConfiguration},
    media::UploadedSound,
    runtime::RuntimeError,
};
use std::collections::HashSet;
#[cfg(any(test, target_os = "linux"))]
use std::path::Path;

#[cfg(test)]
const MAX_DURATION_SECONDS: usize = 120;

#[cfg(test)]
pub(super) fn with_path<T>(
    upload: &UploadedSound,
    open: impl FnOnce(&Path) -> Result<T, MediaError>,
) -> Result<T, MediaError> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (upload, open);
        Err(MediaError::Unavailable)
    }
    #[cfg(target_os = "linux")]
    {
        use std::{fs::File, io::Write, os::fd::FromRawFd};
        // SAFETY: the name is a NUL-terminated C literal, and a successful call returns an owned FD.
        let fd = unsafe { libc::memfd_create(c"rptadv-message".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(MediaError::Io);
        }
        // SAFETY: this code owns the open descriptor on success.
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(upload.bytes()).map_err(|_| MediaError::Io)?;
        // The selected provider opens and owns its own descriptor before this file is dropped.
        open(Path::new(&format!("/proc/self/fd/{fd}")))
    }
}

fn uploads(configuration: &RuntimeConfiguration) -> impl Iterator<Item = &UploadedSound> {
    configuration.scopes.values().flat_map(|scope| {
        scope
            .messages
            .uploaded_sounds()
            .chain(scope.media.uploaded_sounds())
    })
}

fn changed<'a>(
    configuration: &'a RuntimeConfiguration,
    previous: Option<&'a RuntimeConfiguration>,
) -> impl Iterator<Item = &'a UploadedSound> {
    let mut validated: HashSet<_> = previous.into_iter().flat_map(uploads).collect();
    uploads(configuration).filter(move |upload| validated.insert(*upload))
}

fn invalid() -> RuntimeError {
    RuntimeError::Config(ConfigError::Structure {
        section: "message".into(),
        message: "invalid uploaded sound".into(),
    })
}

#[cfg(target_os = "linux")]
pub(super) const SOCKET: &str = "/run/rpt-advanced-media/prepare.sock";

#[cfg(target_os = "linux")]
pub(super) fn installed_uid() -> Result<u32, MediaError> {
    rptadv_station_ipc::local_service_uid("rpt-advanced-media").map_err(|_| MediaError::Unavailable)
}

#[cfg(target_os = "linux")]
pub(super) async fn prepare(
    #[cfg(test)] peer: Option<&super::OrdinaryFilePeer>,
    identity: rptadv_media_ipc::Identity,
    upload: &UploadedSound,
    budget: std::time::Duration,
) -> std::io::Result<Option<(u32, zeroize::Zeroizing<Vec<f32>>)>> {
    #[cfg(test)]
    if let Some(peer) = peer {
        return rptadv_media_ipc::prepare_upload(
            &peer.path,
            peer.uid,
            identity,
            upload.bytes(),
            budget,
        )
        .await;
    }
    let uid = tokio::task::spawn_blocking(installed_uid)
        .await?
        .map_err(|_| std::io::ErrorKind::NotFound)?;
    rptadv_media_ipc::prepare_upload(Path::new(SOCKET), uid, identity, upload.bytes(), budget).await
}

impl NativeMediaPreparer {
    /// Validation runs on the configuration caller's time, never in the
    /// station's serialized operation. An unchanged clip needs no service.
    pub(crate) fn validate_message_uploads(
        &self,
        configuration: &RuntimeConfiguration,
        previous: Option<&RuntimeConfiguration>,
    ) -> Result<(), RuntimeError> {
        let mut pending = changed(configuration, previous).peekable();
        if pending.peek().is_none() {
            return Ok(());
        }
        #[cfg(not(target_os = "linux"))]
        return Err(RuntimeError::Preparation);
        #[cfg(target_os = "linux")]
        std::thread::scope(|scope| {
            // The caller may already have a Tokio context. Use one bounded
            // executor for this reservation and join it before returning.
            std::thread::Builder::new()
                .name("rptadv-upload".into())
                .spawn_scoped(scope, move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .max_blocking_threads(1)
                        .build()
                        .map_err(|_| RuntimeError::Preparation)?;
                    let budget = std::time::Duration::from_millis(u64::from(self.timeout_ms));
                    // The candidate has no authority to play on a station.
                    let identity = rptadv_media_ipc::Identity::new();
                    for upload in pending {
                        let reply = runtime.block_on(prepare(
                            #[cfg(test)]
                            self.ordinary_file_peer.as_ref(),
                            identity,
                            upload,
                            budget,
                        ));
                        match reply {
                            Ok(Some(_)) => (),
                            Ok(None) => return Err(invalid()),
                            Err(_) => return Err(RuntimeError::Preparation),
                        }
                    }
                    Ok(())
                })
                .map_err(|_| RuntimeError::Preparation)?
                .join()
                .map_err(|_| RuntimeError::Preparation)?
        })
    }

    /// Existing descriptor-backed fixtures validate the native decoder in
    /// isolation. Installed controllers always require the media service.
    #[cfg(test)]
    pub(crate) fn validate_fixture_uploads(
        &self,
        configuration: &RuntimeConfiguration,
        previous: Option<&RuntimeConfiguration>,
    ) -> Result<(), RuntimeError> {
        for upload in changed(configuration, previous) {
            self.validate_uploaded_sound(upload)
                .map_err(|error| match error {
                    MediaError::Io | MediaError::Unavailable | MediaError::IncompatibleAdapter => {
                        RuntimeError::Preparation
                    }
                    _ => invalid(),
                })?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn validate_uploaded_sound(&self, upload: &UploadedSound) -> Result<(), MediaError> {
        let cancellation = Cancellation::default();
        let control = raw_cancellation(&cancellation);
        let mut stream = with_path(upload, |path| self.file.open_path(path, &control))?;
        stream.await_format(&control)?;
        let max_samples = stream.rate.expect("format was observed") as usize * MAX_DURATION_SECONDS;
        let mut length = 0;
        let mut samples = [0.0; 2048];
        loop {
            let n = stream.blocking_read(&mut samples, &control)?;
            if n == 0 {
                return Ok(());
            }
            length += n;
            if length > max_samples {
                return Err(MediaError::InvalidOutput);
            }
        }
    }
}

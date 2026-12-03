//! Decode and validate uploaded Message Part audio through the selected file provider.

use super::{NativeMediaPreparer, raw_cancellation};
use rpt_advanced_core::{
    config::{ConfigError, resources::generation::RuntimeConfiguration},
    media::{Cancellation, MediaError, UploadedSound},
    runtime::RuntimeError,
};
use std::{collections::HashSet, path::Path};

const MAX_DURATION_SECONDS: usize = 120;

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

impl NativeMediaPreparer {
    pub(crate) fn validate_message_uploads(
        &self,
        configuration: &RuntimeConfiguration,
        previous: Option<&RuntimeConfiguration>,
    ) -> Result<(), RuntimeError> {
        let mut validated: HashSet<_> = previous.into_iter().flat_map(uploads).collect();
        for upload in uploads(configuration) {
            if validated.insert(upload) {
                self.validate_uploaded_sound(upload)
                    .map_err(|error| match error {
                        MediaError::Io
                        | MediaError::Unavailable
                        | MediaError::IncompatibleAdapter => RuntimeError::Preparation,
                        _ => RuntimeError::Config(ConfigError::Structure {
                            section: "message".into(),
                            message: "invalid uploaded sound".into(),
                        }),
                    })?;
            }
        }
        Ok(())
    }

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

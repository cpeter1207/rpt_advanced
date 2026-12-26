//! Station-scoped preparation clients, finite playback and native-rate conversion.

use crate::abi as ffi;
use rpt_advanced_core::media::{
    Cancellation, FileRequest, MediaError, PreparedAudio, SpeechRequest, StationMediaSession,
};
use std::{
    ffi::{CStr, CString},
    mem::size_of,
    path::Path,
    ptr::{self, NonNull},
    sync::Arc,
};

#[cfg(test)]
use std::ffi::c_void;

#[path = "media/finite.rs"]
mod finite;
#[path = "media/prewarm.rs"]
pub(crate) mod prewarm;
pub use prewarm::ActivityGuard;
#[cfg(test)]
#[path = "media/speech.rs"]
mod speech;
#[cfg(target_os = "linux")]
#[path = "media/speech_control.rs"]
pub(crate) mod speech_control;
#[cfg(test)]
#[path = "media/speech_disk.rs"]
mod speech_disk;
#[cfg(any(test, target_os = "linux"))]
#[path = "media/voice_identity.rs"]
mod voice_identity;
#[cfg(test)]
pub(crate) const SPEECH_CACHE_READ_LIMIT: usize = speech_disk::MAX_RECORD_BYTES;
#[path = "media/text.rs"]
pub mod text;
#[path = "media/upload.rs"]
mod upload;
#[path = "media/worker.rs"]
mod worker;

/// Station preparation clients. Only provider fixtures create local adapter contexts.
#[derive(Clone)]
pub struct NativeMediaPreparer {
    #[cfg(target_os = "linux")]
    pub(crate) speech_selection: speech_control::Publisher,
    #[cfg(all(test, target_os = "linux"))]
    ordinary_file_peer: Option<OrdinaryFilePeer>,
    timeout_ms: u32,
    pub(crate) activity: Arc<prewarm::Activity>,
    lifecycle: Arc<std::sync::Mutex<Option<Arc<worker::Lifecycle>>>>,
    #[cfg(test)]
    file_api: FileDescriptor,
    #[cfg(test)]
    speech_api: SpeechDescriptor,
    #[cfg(test)]
    file: Arc<Context>,
    #[cfg(test)]
    speech: Arc<Context>,
}
#[cfg(all(test, target_os = "linux"))]
#[derive(Clone)]
pub(crate) struct OrdinaryFilePeer {
    pub(crate) path: std::path::PathBuf,
    pub(crate) uid: u32,
    pub(crate) pid: i32,
    pub(crate) source_rate: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

/// File capability descriptor selected by the composition loader.
pub type FileDescriptor = ffi::rptadv_file_descriptor;
/// Speech capability descriptor selected independently by the composition loader.
pub type SpeechDescriptor = ffi::rptadv_speech_descriptor;

#[cfg(test)]
struct Context {
    handle: NonNull<c_void>,
    destroy: unsafe extern "C" fn(*mut c_void),
    step_stream: unsafe extern "C" fn(
        *mut c_void,
        *const ffi::rptadv_media_cancellation,
        *mut f32,
        usize,
        *mut ffi::rptadv_media_step,
    ) -> i32,
    close_stream: unsafe extern "C" fn(*mut c_void),
    pcm: speech::SpeechCache,
    open_file: Option<
        unsafe extern "C" fn(
            *const c_void,
            *const std::ffi::c_char,
            *const ffi::rptadv_media_cancellation,
            *mut *mut c_void,
        ) -> i32,
    >,
    fixture_prompts: bool,
    open_speech: Option<
        unsafe extern "C" fn(
            *const c_void,
            *const ffi::rptadv_media_speech_request,
            *const ffi::rptadv_media_cancellation,
            *mut *mut c_void,
        ) -> i32,
    >,
}
// SAFETY: descriptor validation guarantees independent streams are concurrency-safe; the
// context handle is immutable and is destroyed only after all session Arcs are released.
#[cfg(test)]
unsafe impl Send for Context {}
#[cfg(test)]
unsafe impl Sync for Context {}
// SAFETY: each validated ABI permits concurrent independent requests. Context destruction
// requires exclusive ownership and cannot race a method borrowing this owner.
#[cfg(test)]
unsafe impl Send for NativeMediaPreparer {}
#[cfg(test)]
unsafe impl Sync for NativeMediaPreparer {}

impl NativeMediaPreparer {
    #[cfg(target_os = "linux")]
    pub(crate) fn start_speech_selection(&self) -> std::io::Result<speech_control::Connection> {
        self.speech_selection
            .start(std::time::Duration::from_millis(u64::from(self.timeout_ms)))
    }

    #[cfg(test)]
    pub(crate) fn with_prompt_fixture(mut self) -> Self {
        Arc::get_mut(&mut self.speech)
            .expect("configure the prompt provider before sharing it")
            .fixture_prompts = true;
        self
    }

    #[cfg(test)]
    /// Open literal speech incrementally at the provider's source rate.
    /// The returned owner retains the prepared speech context until close.
    pub fn open_speech_stream(
        &self,
        request: &SpeechRequest<'_>,
    ) -> Result<SpeechStream, MediaError> {
        let activity = self.activity.begin();
        let mut stream = self.open_speech_until(
            request.text,
            request.model,
            request.speed_percent,
            request.level_db,
            &raw_cancellation(request.cancellation),
        )?;
        stream.foreground = Some(activity);
        Ok(SpeechStream(stream))
    }

    #[cfg(test)]
    fn open_speech_until(
        &self,
        text: &str,
        model: &Path,
        speed_percent: u32,
        level_db: i32,
        cancellation: &ffi::rptadv_media_cancellation,
    ) -> Result<ProviderStream, MediaError> {
        let text = CString::new(text).map_err(|_| MediaError::InvalidRequest)?;
        let model = path_string(model)?;
        let raw = ffi::rptadv_media_speech_request {
            text: text.as_ptr(),
            model: model.as_ptr(),
            speed_percent,
            level_db,
        };
        let mut stream = self.speech.open(|handle| unsafe {
            self.speech.open_speech.unwrap()(
                self.speech.handle.as_ptr(),
                &raw,
                cancellation,
                handle,
            )
        })?;
        stream.await_format(cancellation)?;
        Ok(stream)
    }

    /// Exercise the former writer solely in cache compatibility fixtures.
    #[cfg(test)]
    pub(crate) fn use_speech_cache_directory(&self, directory: std::path::PathBuf) {
        self.speech.pcm.use_disk(directory);
    }

    #[cfg(test)]
    /// Fill the shared source-rate cache without creating a playout ring or touching audio.
    pub(crate) fn warm_speech(
        &self,
        source: &rpt_advanced_core::media::SpeechSource,
        cancelled: &impl Fn() -> bool,
    ) -> Result<(), MediaError> {
        self.speech
            .speech_fragments(source, None, 0, true, cancelled, |_, _, _| Ok(()))
    }

    #[cfg(test)]
    pub(crate) fn warm_timed_speech(
        &self,
        source: &rpt_advanced_core::media::SpeechSource,
        window: speech::Validity,
        now: i64,
        cancelled: &impl Fn() -> bool,
    ) -> Result<(), MediaError> {
        self.speech.speech_fragments(
            source,
            Some(window),
            now,
            false,
            cancelled,
            |_, _, _| Ok(()),
        )
    }

    #[cfg(test)]
    pub(crate) fn expire_speech(&self, now: i64) {
        self.speech.pcm.expire(now);
    }

    /// Validate both legacy descriptor shapes without opening either provider.
    /// Installed services own provider handles and process supervision.
    ///
    /// # Safety
    /// Each non-null pointer must provide a readable size/version prefix and truthfully back
    /// its claimed descriptor size. The loader retains both DSOs and reaper callback code
    /// until this owner and all preparations stop. No operation belongs on an audio worker.
    pub unsafe fn from_descriptors(
        file: *const FileDescriptor,
        speech: *const SpeechDescriptor,
        ffmpeg: &Path,
        piper: &Path,
        timeout_ms: u32,
        reaper: (unsafe extern "C" fn(), unsafe extern "C" fn()),
    ) -> Result<Self, MediaError> {
        if file.is_null() || speech.is_null() {
            return Err(MediaError::IncompatibleAdapter);
        }
        // SAFETY: readable prefixes are inspected before either complete table.
        if unsafe { ptr::addr_of!((*file).struct_size).read() } < size_of::<FileDescriptor>() as u32
            || unsafe { ptr::addr_of!((*file).abi_version).read() } != ffi::RPTADV_MEDIA_ABI_VERSION
            || unsafe { ptr::addr_of!((*speech).struct_size).read() }
                < size_of::<SpeechDescriptor>() as u32
            || unsafe { ptr::addr_of!((*speech).abi_version).read() }
                != ffi::RPTADV_MEDIA_ABI_VERSION
        {
            return Err(MediaError::IncompatibleAdapter);
        }
        // SAFETY: validated sizes back the complete tables.
        let file_api = unsafe { file.read() };
        let speech_api = unsafe { speech.read() };
        // C char is signed on x86 and unsigned on ARM; compare its byte representation.
        if file_api.capability.map(|v| v.to_ne_bytes()[0]) != *b"rptadv.file\0\0\0\0\0"
            || file_api.create.is_none()
            || file_api.destroy.is_none()
            || file_api.open_file.is_none()
            || file_api.step_stream.is_none()
            || file_api.close_stream.is_none()
            || speech_api.capability.map(|v| v.to_ne_bytes()[0]) != *b"rptadv.speech\0\0\0"
            || speech_api.create.is_none()
            || speech_api.destroy.is_none()
            || speech_api.open_speech.is_none()
            || speech_api.step_stream.is_none()
            || speech_api.close_stream.is_none()
        {
            return Err(MediaError::IncompatibleAdapter);
        }
        #[cfg(not(test))]
        let _ = reaper;
        let ffmpeg = path_string(ffmpeg)?;
        let piper = path_string(piper)?;
        if timeout_ms == 0 || ffmpeg.as_bytes().is_empty() || piper.as_bytes().is_empty() {
            return Err(MediaError::InvalidRequest);
        }
        #[cfg(test)]
        let (file, speech) = {
            let mut config = ffi::rptadv_media_config {
                struct_size: size_of::<ffi::rptadv_media_config>() as u32,
                abi_version: ffi::RPTADV_MEDIA_ABI_VERSION,
                executable: ffmpeg.as_ptr(),
                timeout_ms,
                reaper_acquire: Some(reaper.0),
                reaper_release: Some(reaper.1),
            };
            let mut handle = ptr::null_mut();
            // SAFETY: strings/config remain borrowed through synchronous creation.
            status(unsafe { file_api.create.unwrap()(&config, &mut handle) })?;
            let file = Context {
                handle: NonNull::new(handle).ok_or(MediaError::IncompatibleAdapter)?,
                destroy: file_api.destroy.unwrap(),
                step_stream: file_api.step_stream.unwrap(),
                close_stream: file_api.close_stream.unwrap(),
                pcm: speech::SpeechCache::default(),
                open_file: file_api.open_file,
                fixture_prompts: false,
                open_speech: None,
            };
            config.executable = piper.as_ptr();
            handle = ptr::null_mut();
            // SAFETY: as above. The first owner rolls back if the second provider rejects creation.
            status(unsafe { speech_api.create.unwrap()(&config, &mut handle) })?;
            let speech = Context {
                handle: NonNull::new(handle).ok_or(MediaError::IncompatibleAdapter)?,
                destroy: speech_api.destroy.unwrap(),
                step_stream: speech_api.step_stream.unwrap(),
                close_stream: speech_api.close_stream.unwrap(),
                pcm: speech::SpeechCache::default(),
                open_file: None,
                fixture_prompts: false,
                open_speech: speech_api.open_speech,
            };
            (file, speech)
        };
        Ok(Self {
            #[cfg(all(test, target_os = "linux"))]
            ordinary_file_peer: None,
            #[cfg(target_os = "linux")]
            speech_selection: speech_control::Publisher::default(),
            timeout_ms,
            activity: Arc::default(),
            lifecycle: Arc::default(),
            #[cfg(test)]
            file_api,
            #[cfg(test)]
            speech_api,
            #[cfg(test)]
            file: Arc::new(file),
            #[cfg(test)]
            speech: Arc::new(speech),
        })
    }
}

#[cfg(test)]
/// Exclusive source-rate speech stream. No collection, conversion or audio-thread work.
pub struct SpeechStream(ProviderStream);

#[cfg(test)]
struct ProviderStream {
    context: Arc<Context>,
    handle: *mut c_void,
    rate: Option<u32>,
    has_pcm: bool,
    eof: bool,
    foreground: Option<ActivityGuard>,
}

// SAFETY: the provider supports transferring an exclusively owned stream between workers.
#[cfg(test)]
unsafe impl Send for ProviderStream {}

#[cfg(test)]
enum StreamStep {
    Pending,
    Samples(usize),
    Eof,
}

#[cfg(test)]
impl ProviderStream {
    fn step(
        &mut self,
        output: &mut [f32],
        cancel: &ffi::rptadv_media_cancellation,
    ) -> Result<StreamStep, MediaError> {
        if output.is_empty() {
            return Err(MediaError::InvalidRequest);
        }
        if self.eof {
            return Ok(StreamStep::Eof);
        }
        let mut event = ffi::rptadv_media_step {
            kind: u32::MAX,
            sample_rate_hz: 0,
            samples: 0,
        };
        // SAFETY: a single worker owns the stream; all pointers are valid for this call.
        status(unsafe {
            (self.context.step_stream)(
                self.handle,
                cancel,
                output.as_mut_ptr(),
                output.len(),
                &mut event,
            )
        })?;
        use ffi::{
            rptadv_media_step_kind_RPTADV_MEDIA_STEP_EOF as EOF,
            rptadv_media_step_kind_RPTADV_MEDIA_STEP_FORMAT_READY as FORMAT,
            rptadv_media_step_kind_RPTADV_MEDIA_STEP_PENDING as PENDING,
            rptadv_media_step_kind_RPTADV_MEDIA_STEP_SAMPLES as SAMPLES,
        };
        match (event.kind, event.sample_rate_hz, event.samples) {
            (PENDING, 0, 0) => Ok(StreamStep::Pending),
            (FORMAT, rate @ 8000..=192000, 0) if self.rate.is_none() => {
                self.rate = Some(rate);
                Ok(StreamStep::Pending)
            }
            (SAMPLES, 0, n)
                if self.rate.is_some()
                    && n > 0
                    && n <= output.len()
                    && output[..n].iter().all(|s| s.is_finite() && s.abs() <= 1.0) =>
            {
                self.has_pcm = true;
                Ok(StreamStep::Samples(n))
            }
            (EOF, 0, 0) if self.has_pcm => {
                self.eof = true;
                Ok(StreamStep::Eof)
            }
            _ => Err(MediaError::InvalidOutput),
        }
    }

    fn await_format(&mut self, cancel: &ffi::rptadv_media_cancellation) -> Result<(), MediaError> {
        loop {
            self.step(&mut [0.0], cancel)?;
            if self.rate.is_some() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn blocking_read(
        &mut self,
        output: &mut [f32],
        cancel: &ffi::rptadv_media_cancellation,
    ) -> Result<usize, MediaError> {
        loop {
            match self.step(output, cancel)? {
                StreamStep::Samples(n) => return Ok(n),
                StreamStep::Eof => return Ok(0),
                StreamStep::Pending => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
    }
}

#[cfg(test)]
impl SpeechStream {
    /// Provider PCM clock; conversion belongs solely to the consuming shared ring.
    pub fn sample_rate_hz(&self) -> u32 {
        self.0.rate.expect("validated before publishing speech")
    }

    /// This text preparation worker may wait for more provider data.
    pub fn read(
        &mut self,
        output: &mut [f32],
        cancelled: &impl Fn() -> bool,
    ) -> Result<usize, MediaError> {
        if cancelled() {
            return Err(MediaError::Cancelled);
        }
        self.0
            .blocking_read(output, &closure_cancellation(cancelled))
    }
}

#[cfg(test)]
impl Drop for ProviderStream {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: one owner retains the context throughout close, including error paths.
            unsafe { (self.context.close_stream)(self.handle) };
        }
    }
}

#[cfg(test)]
impl Context {
    fn open_path(
        self: &Arc<Self>,
        path: &Path,
        cancellation: &ffi::rptadv_media_cancellation,
    ) -> Result<ProviderStream, MediaError> {
        let path = path_string(path)?;
        let open = self.open_file.ok_or(MediaError::IncompatibleAdapter)?;
        // SAFETY: the context is pinned and strings and cancellation owner are borrowed.
        self.open(|out| unsafe { open(self.handle.as_ptr(), path.as_ptr(), cancellation, out) })
    }

    fn open(
        self: &Arc<Self>,
        open: impl FnOnce(*mut *mut c_void) -> i32,
    ) -> Result<ProviderStream, MediaError> {
        let mut handle = ptr::null_mut();
        let code = open(&mut handle);
        let stream = ProviderStream {
            context: Arc::clone(self),
            handle,
            rate: None,
            has_pcm: false,
            eof: false,
            foreground: None,
        };
        status(code)?;
        if handle.is_null() {
            return Err(MediaError::InvalidOutput);
        }
        Ok(stream)
    }

    fn collect_stream(
        self: &Arc<Self>,
        cancellation: &Cancellation,
        open: impl FnOnce(*mut *mut c_void) -> i32,
    ) -> Result<PreparedAudio, MediaError> {
        let mut stream = self.open(open)?;
        let control = raw_cancellation(cancellation);
        stream.await_format(&control)?;
        let rate = stream.rate.expect("format was observed");
        let mut samples = Vec::new();
        let mut chunk = [0.0; 2048];
        loop {
            let n = stream.blocking_read(&mut chunk, &control)?;
            if n == 0 {
                break;
            }
            samples.try_reserve(n).map_err(|_| MediaError::Io)?;
            samples.extend_from_slice(&chunk[..n]);
        }
        drop(stream);
        native(rate, &samples, cancellation)
    }
}
#[cfg(test)]
impl Context {
    fn render_speech(
        self: &Arc<Self>,
        source: &rpt_advanced_core::media::SpeechSource,
        validity: Option<speech::Validity>,
        now: i64,
        cancelled: &impl Fn() -> bool,
    ) -> Result<PreparedAudio, MediaError> {
        let mut complete = Vec::new();
        let mut rate = 0;
        self.speech_fragments(
            source,
            validity,
            now,
            false,
            cancelled,
            |clip, pause, gain| {
                rate = clip.rate;
                validate_source_count((complete.len() + pause + clip.samples.len()) as u64)?;
                complete.resize(complete.len() + pause, 0.0);
                complete.extend(clip.samples.iter().map(|sample| sample * gain));
                Ok(())
            },
        )?;
        PreparedAudio::new(rate, complete)
    }

    fn speech_fragments(
        self: &Arc<Self>,
        source: &rpt_advanced_core::media::SpeechSource,
        validity: Option<speech::Validity>,
        now: i64,
        persist: bool,
        cancelled: &impl Fn() -> bool,
        mut emit: impl FnMut(speech::Clip, usize, f32) -> Result<(), MediaError>,
    ) -> Result<(), MediaError> {
        let speed = source.speed_percent;
        let model = path_string(&source.model)?;
        let voice = speech_disk::DiskCache::voice_key(&source.model);
        let gain = 10_f32.powf(source.level_db as f32 / 20.0);
        let cancellation = closure_cancellation(cancelled);
        let open = self.open_speech.ok_or(MediaError::IncompatibleAdapter)?;
        let mut rate = None;
        let now = if validity.is_some() {
            now
        } else {
            self.pcm.now()
        };
        for fragment in speech::fragments(&source.text) {
            let validity = fragment.period.map(|period| {
                let base = validity.map_or(now, |(start, _)| start);
                let from = base - base.rem_euclid(period);
                (from, from + period)
            });
            if cancelled() {
                return Err(MediaError::Cancelled);
            }
            let key = speech::Key::new(voice, speed, &fragment.text, validity);
            let clip = if let Some(clip) = self.pcm.lookup(key, now) {
                clip
            } else {
                let text =
                    CString::new(fragment.text.as_str()).map_err(|_| MediaError::InvalidRequest)?;
                let request = ffi::rptadv_media_speech_request {
                    text: text.as_ptr(),
                    model: model.as_ptr(),
                    speed_percent: speed,
                    level_db: 0,
                };
                // SAFETY: request fields and the borrowed cancellation live through open.
                let mut stream = self.open(|out| unsafe {
                    open(self.handle.as_ptr(), &request, &cancellation, out)
                })?;
                stream.await_format(&cancellation)?;
                let mut pcm = Vec::new();
                let mut buffer = [0.0; 2048];
                loop {
                    if cancelled() {
                        return Err(MediaError::Cancelled);
                    }
                    let read = stream.blocking_read(&mut buffer, &cancellation)?;
                    if read == 0 {
                        break;
                    }
                    validate_source_count((pcm.len() + read) as u64)?;
                    pcm.extend_from_slice(&buffer[..read]);
                }
                let clip = speech::Clip {
                    rate: stream.rate.ok_or(MediaError::InvalidOutput)?,
                    samples: speech::trim(pcm).into(),
                };
                self.pcm.insert(key, clip.clone());
                clip
            };
            if *rate.get_or_insert(clip.rate) != clip.rate {
                return Err(MediaError::InvalidOutput);
            }
            if persist && !cancelled() {
                self.pcm.persist(key, &source.model, voice, &clip);
            }
            let padding = speech::pause_samples(clip.rate, fragment.pause_ms, speed);
            emit(clip, padding, gain)?;
        }
        rate.map(|_| ()).ok_or(MediaError::InvalidRequest)
    }
}

#[cfg(test)]
impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: exclusive owner drops only after all borrowed preparations return.
        unsafe {
            (self.destroy)(self.handle.as_ptr());
        }
    }
}
impl rpt_advanced_core::runtime::NativeFilePreparer for NativeMediaPreparer {
    #[cfg(not(test))]
    fn file(&self, request: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
        let _ = request;
        Err(MediaError::Unavailable)
    }

    #[cfg(test)]
    fn file(&self, request: &FileRequest<'_>) -> Result<PreparedAudio, MediaError> {
        let _foreground = self.activity.begin();
        let path = path_string(request.path)?;
        let cancellation = raw_cancellation(request.cancellation);
        self.file.collect_stream(request.cancellation, |output| {
            // SAFETY: all arguments are borrowed through this synchronous open call.
            unsafe {
                self.file_api.open_file.unwrap()(
                    self.file.handle.as_ptr(),
                    path.as_ptr(),
                    &cancellation,
                    output,
                )
            }
        })
    }
}
impl NativeMediaPreparer {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn with_ordinary_file_peer(mut self, peer: OrdinaryFilePeer) -> Self {
        self.ordinary_file_peer = Some(peer);
        self
    }

    fn build_station(
        &self,
        node: &str,
        generation: u64,
        ordinary_authority: Option<rpt_advanced_core::runtime::OrdinaryMediaAuthority>,
    ) -> Result<worker::StationSession, MediaError> {
        let lifecycle = {
            let mut slot = self.lifecycle.lock().unwrap();
            match slot.as_ref() {
                Some(life) => Arc::clone(life),
                None => {
                    let life = Arc::new(worker::Lifecycle::with_activity(Arc::clone(
                        &self.activity,
                    ))?);
                    *slot = Some(Arc::clone(&life));
                    life
                }
            }
        };
        worker::StationSession::with_lifecycle(
            node.to_owned(),
            generation,
            #[cfg(test)]
            Arc::clone(&self.file),
            #[cfg(test)]
            Arc::clone(&self.speech),
            lifecycle,
        )
        .map(|session| {
            let session = session.with_ordinary_authority(
                ordinary_authority,
                self.timeout_ms,
                #[cfg(target_os = "linux")]
                self.speech_selection.client(),
            );
            #[cfg(all(test, target_os = "linux"))]
            let session = session.with_ordinary_file_peer(self.ordinary_file_peer.clone());
            session
        })
    }
}

impl rpt_advanced_core::runtime::NativeMediaPreparer for NativeMediaPreparer {
    #[cfg(not(test))]
    fn station(
        &self,
        _node: &str,
        _generation: u64,
    ) -> Result<Box<dyn StationMediaSession>, MediaError> {
        Err(MediaError::Unavailable)
    }

    #[cfg(test)]
    fn station(
        &self,
        node: &str,
        generation: u64,
    ) -> Result<Box<dyn StationMediaSession>, MediaError> {
        self.build_station(node, generation, None)
            .map(|session| Box::new(session) as Box<dyn StationMediaSession>)
    }

    fn station_for_scope(
        &self,
        authority: rpt_advanced_core::runtime::OrdinaryMediaAuthority,
    ) -> Result<Box<dyn StationMediaSession>, MediaError> {
        self.build_station(
            &authority.port().to_string(),
            authority.generation(),
            Some(authority),
        )
        .map(|session| Box::new(session) as Box<dyn StationMediaSession>)
    }
}
impl rpt_advanced_core::runtime::NativeSpeechPreparer for NativeMediaPreparer {
    #[cfg(not(test))]
    fn speech(&self, request: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
        let _ = request;
        Err(MediaError::Unavailable)
    }

    #[cfg(test)]
    fn speech(&self, request: &SpeechRequest<'_>) -> Result<PreparedAudio, MediaError> {
        let _foreground = self.activity.begin();
        let text = CString::new(request.text).map_err(|_| MediaError::InvalidRequest)?;
        let model = path_string(request.model)?;
        let raw = ffi::rptadv_media_speech_request {
            text: text.as_ptr(),
            model: model.as_ptr(),
            speed_percent: request.speed_percent,
            level_db: request.level_db,
        };
        let cancellation = raw_cancellation(request.cancellation);
        self.speech.collect_stream(request.cancellation, |output| {
            // SAFETY: strings, callback context and request outlive the synchronous operation.
            unsafe {
                self.speech_api.open_speech.unwrap()(
                    self.speech.handle.as_ptr(),
                    &raw,
                    &cancellation,
                    output,
                )
            }
        })
    }
}
fn path_string(path: &Path) -> Result<CString, MediaError> {
    CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| MediaError::InvalidRequest)
}
#[cfg(test)]
fn raw_cancellation(token: &Cancellation) -> ffi::rptadv_media_cancellation {
    unsafe extern "C" fn cancelled(context: *const c_void) -> u32 {
        // SAFETY: only raw_cancellation supplies this pointer; token outlives the call.
        u32::from(unsafe { &*context.cast::<Cancellation>() }.is_cancelled())
    }
    ffi::rptadv_media_cancellation {
        context: ptr::from_ref(token).cast(),
        is_cancelled: Some(cancelled),
    }
}
#[cfg(test)]
fn closure_cancellation<F: Fn() -> bool>(cancelled: &F) -> ffi::rptadv_media_cancellation {
    unsafe extern "C" fn callback<F: Fn() -> bool>(context: *const c_void) -> u32 {
        // SAFETY: this pointer is borrowed for the synchronous provider invocation.
        u32::from(unsafe { (*context.cast::<F>())() })
    }
    ffi::rptadv_media_cancellation {
        context: ptr::from_ref(cancelled).cast(),
        is_cancelled: Some(callback::<F>),
    }
}

#[cfg(test)]
fn status(code: i32) -> Result<(), MediaError> {
    Err(match code {
        0 => return Ok(()),
        -1 => MediaError::InvalidRequest,
        -2 => MediaError::Unavailable,
        -3 => MediaError::Io,
        -4 => MediaError::ProcessFailed,
        -5 => MediaError::TimedOut,
        -6 => MediaError::Cancelled,
        -7 => MediaError::InvalidOutput,
        _ => MediaError::IncompatibleAdapter,
    })
}

pub(crate) fn native(
    rate: u32,
    source: &[f32],
    cancellation: &Cancellation,
) -> Result<PreparedAudio, MediaError> {
    // SAFETY: the linked provider retains its immutable descriptor and callback code.
    unsafe { native_with_descriptor(rate, source, cancellation, ffi::rpcr3_descriptor()) }
}

// The provider retains the descriptor and callback code throughout this synchronous conversion.
unsafe fn native_with_descriptor(
    rate: u32,
    source: &[f32],
    cancellation: &Cancellation,
    pointer: *const ffi::rpcr3_descriptor,
) -> Result<PreparedAudio, MediaError> {
    if cancellation.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    if rate == 0 || source.is_empty() || source.iter().any(|v| !v.is_finite() || v.abs() > 1.0) {
        return Err(MediaError::InvalidOutput);
    }
    // Finite media has no clock drift or PLC. Preload the real source, then
    // supply only the zero context required by the provider's intrinsic delay.
    // Trim that prefix and retain exactly ceil(source_frames * 48000 / source_rate).
    let count = source.len() as u64;
    validate_source_count(count)?;
    let output_count = (source.len() as u64)
        .checked_mul(48000)
        .ok_or(MediaError::InvalidOutput)?
        .div_ceil(u64::from(rate));
    let api = unsafe { crate::link::ring::checked_descriptor(pointer) }
        .map_err(|_| MediaError::IncompatibleAdapter)?;
    if api.capability_name.is_null()
        || unsafe { CStr::from_ptr(api.capability_name) } != c"rptadv.rate-adjusting-pcm-ring.f32"
        || api.ring_create.is_none()
        || api.ring_destroy.is_none()
        || api.ring_producer_push.is_none()
        || api.ring_consumer_render_sample.is_none()
        || api.ring_output_delay.is_none()
    {
        return Err(MediaError::IncompatibleAdapter);
    }
    struct Ring(ffi::rpcr3_descriptor, NonNull<ffi::rpcr3_ring>);
    impl Drop for Ring {
        fn drop(&mut self) {
            // SAFETY: stopped local ring has no other endpoint owner.
            unsafe {
                self.0.ring_destroy.unwrap()(self.1.as_ptr());
            }
        }
    }
    let config = ffi::rpcr3_config {
        struct_size: size_of::<ffi::rpcr3_config>() as u32,
        abi_version: ffi::RPCR3_ABI_VERSION,
        capacity_samples: count.max(512),
        input_rate_hz: rate,
        output_rate_hz: 48000,
        reserve_samples: 0,
        target_samples: 0,
        max_producer_samples: count.max(512),
        max_output_samples: 1,
        plc_mode: 0,
    };
    let mut handle = ptr::null_mut();
    if unsafe { api.ring_create.unwrap()(&config, &mut handle) } != 0 {
        return Err(MediaError::IncompatibleAdapter);
    }
    let ring = Ring(
        api,
        NonNull::new(handle).ok_or(MediaError::IncompatibleAdapter)?,
    );
    let mut delay = 0;
    // SAFETY: this local ring is live and delay is writable count storage.
    if unsafe { api.ring_output_delay.unwrap()(ring.1.as_ptr(), &mut delay) } != 0 {
        return Err(MediaError::InvalidOutput);
    }
    let mut padding = delay
        .checked_add(1)
        .and_then(|frames| frames.checked_mul(u64::from(rate)))
        .ok_or(MediaError::InvalidOutput)?
        .div_ceil(48000);
    let render_bound = output_count
        .checked_add(delay)
        .and_then(|frames| frames.checked_add(512))
        .ok_or(MediaError::InvalidOutput)?;
    // Leave room inside the provider's normalized ring for interpolation peaks.
    // Its startup context is still trimmed in the original sample coordinates.
    const HEADROOM: f32 = 4.0;
    let mut scaled = [0.0; 512];
    for block in source.chunks(scaled.len()) {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        for (output, input) in scaled.iter_mut().zip(block) {
            *output = *input / HEADROOM;
        }
        let count = block.len() as u64;
        let mut accepted = 0;
        // SAFETY: the private ring and the complete encoded prefix are live.
        if unsafe {
            api.ring_producer_push.unwrap()(ring.1.as_ptr(), scaled.as_ptr(), count, &mut accepted)
        } != 0
            || accepted != count
        {
            return Err(MediaError::InvalidOutput);
        }
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(output_count as usize)
        .map_err(|_| MediaError::Io)?;
    // Context is not playable PCM. Refill it as space becomes available so
    // finite conversion needs no second converter or padded source allocation.
    let zeros = [0.0; 512];
    for _ in 0..render_bound {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        if padding != 0 {
            let offered = padding.min(zeros.len() as u64);
            let mut accepted = 0;
            // SAFETY: the fixed zero block and output count remain live for this call.
            if unsafe {
                api.ring_producer_push.unwrap()(
                    ring.1.as_ptr(),
                    zeros.as_ptr(),
                    offered,
                    &mut accepted,
                )
            } != 0
                || accepted > offered
            {
                return Err(MediaError::InvalidOutput);
            }
            padding -= accepted;
        }
        let mut sample = 0.0;
        let mut real = false;
        if unsafe {
            api.ring_consumer_render_sample.unwrap()(ring.1.as_ptr(), &mut sample, &mut real)
        } != 0
        {
            return Err(MediaError::InvalidOutput);
        }
        if real {
            if delay != 0 {
                delay -= 1;
            } else {
                output.push(sample);
            }
        }
        if output.len() as u64 == output_count {
            let mut peak = rpt_advanced_core::audio::PeakGuard::new(48_000);
            for block in output.chunks_mut(960) {
                for sample in block.iter_mut() {
                    *sample *= HEADROOM;
                }
                peak.apply(block);
            }
            return PreparedAudio::new(48000, output);
        }
    }
    Err(MediaError::InvalidOutput)
}

fn validate_source_count(count: u64) -> Result<(), MediaError> {
    if count <= u64::from(u32::MAX) {
        Ok(())
    } else {
        Err(MediaError::InvalidOutput)
    }
}

#[cfg(test)]
mod tests;

//! The installed Product honors the existing descriptor ABI without loading
//! an in-process decoder, synthesizer or implicit unscoped provider.
#![cfg(target_os = "linux")]

use rpt_advanced_core::{
    media::{Cancellation, FileRequest, MediaError, SpeechRequest},
    runtime::{NativeFilePreparer as _, NativeMediaPreparer as _, NativeSpeechPreparer as _},
};
use rptadv_product::media::NativeMediaPreparer;
use std::{
    ffi::c_void,
    path::Path,
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};

#[test]
fn station_media_checks_descriptors_but_never_starts_an_in_process_provider() {
    static STARTS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn file(
        _: *const rptadv_file_adapter::abi::RawConfig,
        _: *mut *mut c_void,
    ) -> i32 {
        STARTS.fetch_add(1, Ordering::SeqCst);
        -2
    }
    unsafe extern "C" fn speech(
        _: *const rptadv_speech_adapter::abi::RawConfig,
        _: *mut *mut c_void,
    ) -> i32 {
        STARTS.fetch_add(1, Ordering::SeqCst);
        -2
    }
    unsafe extern "C" fn reaper() {}
    // SAFETY: the linked adapters return pointers to static ABI descriptors.
    let mut files = unsafe { rptadv_file_adapter::rptadv_file_adapter_descriptor().read() };
    let mut voices = unsafe { rptadv_speech_adapter::rptadv_speech_adapter_descriptor().read() };
    files.create = Some(file);
    voices.create = Some(speech);
    let path = Path::new("unselected");
    let make = |files: &rptadv_file_adapter::abi::Descriptor,
                voices: &rptadv_speech_adapter::abi::Descriptor| {
        // SAFETY: complete tables are borrowed through admission and all callbacks are static.
        unsafe {
            NativeMediaPreparer::from_descriptors(
                ptr::from_ref(files).cast(),
                ptr::from_ref(voices).cast(),
                path,
                path,
                1_000,
                (reaper, reaper),
            )
        }
    };
    let media = make(&files, &voices);
    assert_eq!(STARTS.load(Ordering::SeqCst), 0);
    let media = media.unwrap();
    let cancellation = Cancellation::default();
    assert_eq!(
        media.file(&FileRequest {
            path,
            cancellation: &cancellation
        }),
        Err(MediaError::Unavailable)
    );
    assert_eq!(
        media.speech(&SpeechRequest {
            text: "Test.",
            model: path,
            speed_percent: 100,
            level_db: 0,
            cancellation: &cancellation,
        }),
        Err(MediaError::Unavailable)
    );
    assert!(matches!(
        media.station("1000", 1),
        Err(MediaError::Unavailable)
    ));
    let mut bad = voices;
    bad.open_speech = None;
    assert!(matches!(
        make(&files, &bad),
        Err(MediaError::IncompatibleAdapter)
    ));
    files.open_file = None;
    assert!(matches!(
        make(&files, &voices),
        Err(MediaError::IncompatibleAdapter)
    ));
    assert_eq!(STARTS.load(Ordering::SeqCst), 0);
}

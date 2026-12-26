#![deny(warnings, missing_docs)]

//! Portable product lifecycle and radio-controller orchestration.

#[allow(warnings, missing_docs, clippy::all)]
pub(crate) mod abi {
    include!(concat!(env!("OUT_DIR"), "/abi.rs"));

    /// Read the size/version prefix before borrowing a complete Product v8 record.
    ///
    /// # Safety
    /// A non-null input must expose the two header scalars for the callback
    /// lifetime; an exact v2 header additionally promises a full aligned v2 record.
    pub(crate) unsafe fn native_receive_v2<'a>(
        prefix: *const UrpNativeReceiveMetadata,
    ) -> Option<&'a UrpNativeReceiveMetadataV2> {
        if prefix.is_null()
            || unsafe {
                std::ptr::addr_of!((*prefix).struct_size).read()
                    != std::mem::size_of::<UrpNativeReceiveMetadataV2>() as u32
                    || std::ptr::addr_of!((*prefix).abi_version).read()
                        != URP_NATIVE_RECEIVE_METADATA_V2_ABI_VERSION
            }
        {
            return None;
        }
        Some(unsafe { &*prefix.cast::<UrpNativeReceiveMetadataV2>() })
    }
}

#[cfg(target_os = "linux")]
pub mod commissioning;
#[cfg(target_os = "linux")]
mod commissioning_calibration;
#[cfg(target_os = "linux")]
pub mod commissioning_hardware;
#[cfg(target_os = "linux")]
mod commissioning_noise;
#[cfg(target_os = "linux")]
mod commissioning_presets;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod commissioning_sa818;
#[cfg(target_os = "linux")]
pub mod configuration_capture;
#[cfg(target_os = "linux")]
pub mod configuration_manifest;
#[cfg(target_os = "linux")]
/// Account-bound encrypted credentials selected by the configuration transaction.
pub mod configuration_private;
#[cfg(target_os = "linux")]
#[path = "configuration_radio/typed.rs"]
pub mod configuration_radio;
#[cfg(target_os = "linux")]
pub mod configuration_transaction;
pub mod control;
pub mod directory;
#[path = "configuration_echolink.rs"]
mod echo_configuration;
pub mod host;
pub mod lifecycle;
pub mod link;
#[cfg(target_os = "linux")]
pub mod management;
pub mod media;
mod network_hub;
pub mod phone;
pub(crate) mod radio_feedback;
mod remote_reply;
pub mod schedule_zone;
mod scheduler_health;
mod service_request;
pub mod services;
pub mod site;
#[cfg(test)]
#[path = "site/iio_tests.rs"]
mod site_iio_tests;
pub(crate) mod status_meter;
pub(crate) mod status_post;
#[cfg(target_os = "linux")]
pub(crate) mod voice_storage;
pub mod worker;

#[cfg(test)]
mod fixture;

#[cfg(all(test, unix))]
mod civil_time_tests;

/// Report value-free product failures away from the audio callback.
fn log_error(message: &str) {
    #[cfg(test)]
    crate::fixture::error_log(3, message);
    let message = std::ffi::CString::new(message).expect("failure text contains no NUL");
    unsafe extern "C" {
        fn syslog(priority: std::ffi::c_int, format: *const std::ffi::c_char, ...);
    }
    // SAFETY: constant format, LOG_ERR and a live NUL-terminated message.
    unsafe { syslog(3, c"%s".as_ptr(), message.as_ptr()) };
}

/// Failure at a host-services boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// An owned worker could not be started or joined.
    Thread,
    /// A public host object was rejected or unavailable.
    Admission,
    /// A requested operation failed.
    Operation,
    /// Storage or an external resource could not be prepared.
    Allocation,
    /// A requested device or peer could not be reserved.
    Reservation,
    /// A peer or device rate/format is unsupported.
    UnsupportedFormat,
    /// PCM conversion failed.
    Translation,
    /// The host ended a live channel without a confirmed remote hangup.
    Hangup,
    /// The peer explicitly ended its call.
    RemoteHangup,
    /// Input or output PCM was malformed.
    InvalidFrame,
    /// The host rejected output.
    Write,
}

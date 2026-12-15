#![deny(warnings, missing_docs)]

//! Portable product lifecycle and radio-controller orchestration.

#[allow(warnings, missing_docs, clippy::all)]
pub(crate) mod abi {
    include!(concat!(env!("OUT_DIR"), "/abi.rs"));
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
#[cfg(target_os = "linux")]
mod station_ipc;
pub(crate) mod status_meter;
pub(crate) mod status_post;
#[cfg(target_os = "linux")]
pub(crate) mod voice_storage;
pub mod worker;

#[cfg(test)]
mod fixture;

#[cfg(all(test, unix))]
mod civil_time_tests;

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

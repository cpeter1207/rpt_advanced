//! Private telephone transport gateway client and Product ABI callbacks.
#[allow(warnings, missing_docs, clippy::all)]
pub mod abi {
    include!(concat!(env!("OUT_DIR"), "/abi.rs"));
}
#[cfg(feature = "native-fixtures")]
pub mod accounts;
mod progress;
#[cfg(feature = "native-fixtures")]
mod sip;
#[cfg(all(test, feature = "native-fixtures"))]
#[path = "../tests/support/sip_registrar.rs"]
mod test_sip_registrar;

#[cfg(feature = "native-fixtures")]
mod jitter;
#[cfg(feature = "native-fixtures")]
pub use jitter::JitterProvider;

/// The private provider or its current call could not complete the operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// A checked provider operation or native lease is unavailable.
    Provider,
    /// The selected registration or call is no longer authoritative.
    Retired,
    /// The caller supplied an inconsistent or out-of-range native operation.
    Input,
}

pub mod calls;

pub mod phone;
#[cfg(feature = "native-fixtures")]
pub mod sip_provider;

pub mod selection;

pub mod frontend;
mod gateway_pcm;

#[cfg(feature = "native-fixtures")]
mod iax;

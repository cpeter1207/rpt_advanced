//! Shared route and response types. No authoring engine, persistence or document generator.
#[cfg(feature = "presentation")]
mod error;
pub mod resource;
pub mod routes;
#[cfg(feature = "presentation")]
pub use error::Fault;
#[cfg(feature = "presentation")]
pub mod schema;

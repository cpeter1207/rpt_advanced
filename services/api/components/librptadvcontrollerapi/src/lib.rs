//! Versioned controller authoring and route description provider.
use rptadv_controller_routes::{Fault, routes, schema};
mod authoring;
mod openapi;
pub mod patch;
pub use authoring::*;

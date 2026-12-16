//! Generation-owned link media, protocol, and released ring integration.

pub(crate) mod dispatcher;
pub mod egress;
mod outbound;
mod phone_speech;
pub(crate) mod private_phone;
pub(crate) mod private_radio;
pub(crate) mod regeneration;
pub mod ring;
pub mod session;
pub(crate) use rptadv_endpoint_audio::source_clock;
pub(crate) mod status_audio;
pub mod text;

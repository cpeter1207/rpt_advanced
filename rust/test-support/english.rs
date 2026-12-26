//! Immutable input for tests that inject overlays or malformed catalog variants.
//! Only test targets include these bytes. Production reads the installed pack at startup.

pub(crate) const ENGLISH: &str = include_str!("/usr/share/rpt-advanced/messages/v1/en-US.ftl");

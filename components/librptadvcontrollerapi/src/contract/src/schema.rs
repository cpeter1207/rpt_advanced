//! Public schema names shared by the HAL and OpenAPI renderers.
use crate::{
    resource::ResourceKind as Kind,
    routes::{Route, Target, View},
};
/// Stable provisionable site sections shared by the first-publication proof.
pub const SITE_SECTIONS: [Kind; 7] = [
    Kind::Radio,
    Kind::RxAudio,
    Kind::RxSignaling,
    Kind::TxAudio,
    Kind::TxSignaling,
    Kind::PeerAudio,
    Kind::TelemetrySettings,
];

/// Whether editing this route updates a provisioned site-level default.
pub fn has_site_defaults(route: &Route) -> bool {
    route.path.starts_with("/configuration/site/")
        && matches!(route.target, Target::Section(kind) if SITE_SECTIONS.contains(&kind))
}

/// Name the create or edit schema for one route.
pub fn name(route: &Route, create: bool) -> String {
    let prefix = if has_site_defaults(route) {
        "site-"
    } else {
        ""
    };
    let suffix = if create { "-create" } else { "" };
    format!("{prefix}{}{suffix}", route.profile)
}

/// Name the public representation schema for a route.
pub fn response_name(route: &Route) -> String {
    let prefix = match route.view {
        Some(View::Configuration) => "configuration-",
        Some(View::Effective) => "effective-",
        Some(View::Status)
            if route.path.starts_with("/status/site/")
                && matches!(
                    route.target,
                    Target::Section(
                        Kind::Radio
                            | Kind::RxSignaling
                            | Kind::TxSignaling
                            | Kind::RxAudio
                            | Kind::TxAudio
                            | Kind::Allstarlink
                            | Kind::Echolink
                            | Kind::PhonePatch
                    )
                ) =>
        {
            // Site defaults do not expose the observations of a live port.
            "status-site-"
        }
        Some(View::Status) => "status-",
        None => "",
    };
    format!("{prefix}{}-response", route.profile)
}

// Value-free HAL error body. Schema generation propagates doc comments into public JSON.
#[derive(serde::Serialize)]
#[cfg_attr(feature = "document", derive(utoipa::ToSchema))]
pub struct ManagementError {
    pub error: &'static str,
    #[serde(rename = "_links")]
    #[cfg_attr(feature="document", schema(value_type=Object))]
    pub links: serde_json::Value,
}

/// Select the public content type advertised for a route.
pub fn media(route: &Route) -> &'static str {
    match route.target {
        Target::VoiceAudio => "audio/ogg",
        Target::OpenApi => "application/json",
        Target::Schema => "application/schema+json",
        _ => "application/hal+json",
    }
}

pub const ANNOUNCEMENT_RATE: u32 = 48_000;
pub const ANNOUNCEMENT_MAX_FRAMES: usize = ANNOUNCEMENT_RATE as usize * 45;
pub const ANNOUNCEMENT_BASE64_MAX: usize = (2 * ANNOUNCEMENT_MAX_FRAMES).div_ceil(3) * 4;

/// Trusted inputs for the controller's OpenAPI document. Never deserialize a public request into this type.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Description {
    /// Configured mount point, without a trailing slash.
    pub mount: String,
    /// Available station owners determine the exact set of public operations.
    pub webrtc: bool,
    pub preview: bool,
    pub access: bool,
    pub voice: bool,
    pub commissioning: bool,
    /// Installed status provider's advertised stream capabilities.
    pub stream_profile: serde_json::Value,
}

impl Description {
    /// Use the same set for dispatch, profile links and route descriptions.
    pub fn routes(&self) -> std::collections::BTreeMap<String, Route> {
        let mut routes =
            crate::routes::inventory_with_voice(self.webrtc, self.preview, self.access, self.voice);
        if self.commissioning {
            routes.extend(
                crate::routes::commissioning_routes()
                    .into_iter()
                    .map(|route| (route.path.clone(), route)),
            );
        }
        routes
    }
}

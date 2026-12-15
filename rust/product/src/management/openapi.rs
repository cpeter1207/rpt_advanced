//! Code-first OpenAPI 3.1 for the authenticated route catalog.
use super::{Fault, Route, Target, schema};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use utoipa::{
    OpenApi, ToSchema,
    openapi::{
        Content, Header, HttpMethod, Object, PathsBuilder, Ref, Required, ResponseBuilder,
        SecurityRequirement, Server, Type,
        path::{OperationBuilder, Parameter, ParameterBuilder, ParameterIn, PathItemBuilder},
        request_body::RequestBodyBuilder,
        security::SecurityScheme,
    },
};

#[derive(Serialize, ToSchema)]
pub(super) struct ManagementError {
    pub error: &'static str,
    #[serde(rename = "_links")]
    #[schema(value_type=Object)]
    pub links: Value,
}

#[derive(OpenApi)]
#[openapi(
    info(title = "Repeater controller management", version = "1"),
    components(schemas(ManagementError))
)]
struct ManagementApi;

fn parameter(
    name: &str,
    location: ParameterIn,
    required: bool,
    description: &str,
    ty: Type,
) -> Parameter {
    ParameterBuilder::new()
        .name(name)
        .parameter_in(location)
        .description(Some(description))
        .required(if required {
            Required::True
        } else {
            Required::False
        })
        .schema(Some(Object::with_type(ty)))
        .build()
}

pub(super) fn media(route: &Route) -> &'static str {
    match route.target {
        Target::VoiceAudio => "audio/ogg",
        Target::OpenApi => "application/json",
        Target::Schema => "application/schema+json",
        _ => "application/hal+json",
    }
}

const DOCUMENTED_METHODS: [(&str, HttpMethod); 5] = [
    ("GET", HttpMethod::Get),
    ("PUT", HttpMethod::Put),
    ("PATCH", HttpMethod::Patch),
    ("POST", HttpMethod::Post),
    ("DELETE", HttpMethod::Delete),
];

pub(super) fn document(mount: &str, routes: &BTreeMap<String, Route>) -> Result<Value, Fault> {
    let mut api = ManagementApi::openapi();
    api.servers = Some(vec![Server::new(mount)]);
    api.security = Some(vec![SecurityRequirement::new(
        "service",
        Vec::<String>::new(),
    )]);
    let components = api.components.as_mut().expect("documented error schema");
    components.add_security_scheme(
        "service",
        SecurityScheme::MutualTls {
            description: Some(
                "Every backend request requires an approved service client certificate.".into(),
            ),
            extensions: None,
        },
    );
    let errors = [
        Fault::Malformed,
        Fault::Forbidden,
        Fault::Missing,
        Fault::Method,
        Fault::Accept,
        Fault::Conflict,
        Fault::Gone,
        Fault::PreconditionFailed,
        Fault::TooLarge,
        Fault::Media,
        Fault::Invalid,
        Fault::PreconditionRequired,
        Fault::Unavailable,
        Fault::MailboxFull,
    ];
    for error in errors {
        let (status, code) = error.wire();
        components.responses.insert(
            status.as_u16().to_string(),
            ResponseBuilder::new()
                .description(code)
                .content(
                    "application/hal+json",
                    Content::new(Some(Ref::from_schema_name("ManagementError"))),
                )
                .build()
                .into(),
        );
    }
    let mut paths = PathsBuilder::new();
    for route in routes.values() {
        let browser_signaling = route.target.is_webrtc();
        let access = route.target.is_access();
        let mailbox = route.target.is_voice();
        let radio_preview = matches!(route.target, Target::RadioPreview(_));
        let commissioning = route.target.is_commissioning();
        let speech_voice = matches!(route.target, Target::SpeechVoices | Target::SpeechVoice);
        let mut item = PathItemBuilder::new();
        let parameters: Vec<_> = route
            .path
            .split('/')
            .filter_map(|v| v.strip_prefix('{')?.strip_suffix('}'))
            .map(|name| {
                let desc = if name == "name" {
                    "Public profile or relation name"
                } else if name == "username" {
                    "Linux login name"
                } else {
                    "Canonical lowercase UUID"
                };
                parameter(name, ParameterIn::Path, true, desc, Type::String)
            })
            .collect();
        if !parameters.is_empty() {
            item = item.parameters(Some(parameters));
        }
        for (name, method) in DOCUMENTED_METHODS
            .into_iter()
            .filter(|(name, _)| route.methods.contains(name))
        {
            let account_member = matches!(
                route.target,
                Target::AccessUser | Target::AccessRole | Target::AccessRoleGroup
            );
            let created_account_member = match (name, route.target) {
                ("POST", Target::AccessUsers) => Some(Target::AccessUser),
                ("POST", Target::AccessRoles) => Some(Target::AccessRole),
                ("POST", Target::AccessRoleGroups) => Some(Target::AccessRoleGroup),
                _ => None,
            };
            let mut op = OperationBuilder::new().summary(Some(format!("{name} {}", route.profile)));
            if mailbox {
                let description = if route.target == Target::VoiceAnnouncements {
                    "Requires a signed-in user with announcement management access to the selected site or port."
                } else if route.target == Target::VoiceSessions && name == "GET" {
                    "Returns the signed-in user's own mailbox unread count with voice messaging access."
                } else if route.target == Target::VoiceSessions {
                    "Opens the signed-in user's own mailbox session using their browser sign-in and voice messaging grant."
                } else {
                    "Requires the signed-in owner of the authenticated mailbox session."
                };
                op = op.description(Some(description));
            }
            if browser_signaling {
                op = op.description(Some(
                    "Requires an OIDC browser principal asserted by an authorized mutual TLS reverse proxy. Session operations bind the principal, port, service boot and session.",
                ));
            }
            if route.target.is_radio_preview() {
                op = op.description(Some("Requires an authorized browser principal. Changes apply temporarily to one live radio and expire automatically."));
            }
            if commissioning {
                op = op.description(Some("Requires an authorized browser operator. Each draft reserves one radio interface. Transmit tests have a separate server deadline."));
            }
            let created_session = name == "POST" && route.target == Target::WebRtcSessions;
            let created_voice = name == "POST" && route.target == Target::SpeechVoices;
            let status_capture =
                matches!(route.target, Target::StatusSnapshot | Target::StatusStream);
            let success = match (name, route.target) {
                ("GET", Target::StatusStream) => "101",
                ("DELETE", _) if access || speech_voice || mailbox => "204",
                ("PUT" | "PATCH", Target::VoiceMessage) => "200",
                ("PUT" | "PATCH", _) if speech_voice => "200",
                ("PUT" | "PATCH", _) if access => "200",
                ("DELETE", Target::RadioPreview(_)) => "204",
                ("DELETE", Target::CommissioningSession) => "204",
                ("GET", _)
                | (
                    _,
                    Target::Operation
                    | Target::MaintenanceLease
                    | Target::RadioPreview(_)
                    | Target::CommissioningSession
                    | Target::WebRtcSession
                    | Target::WebRtcCandidates,
                ) => "200",
                ("POST", _) => "201",
                _ => "202",
            };
            let mut result = ResponseBuilder::new().description(match success {
                "201" if created_session => "Created a private WebRTC signaling session",
                "201" => "Created a registered member",
                "202" => "Accepted desired configuration",
                "204" => "Restored the saved radio settings",
                _ if radio_preview => "Current temporary radio settings",
                _ if browser_signaling => "Current private signaling representation",
                _ => "Current representation or operation receipt",
            });
            let has_response_profile = account_member
                || created_account_member.is_some()
                || !access
                    && !mailbox
                    && (name == "GET"
                        || browser_signaling
                        || radio_preview
                        || speech_voice
                        || matches!(route.target, Target::Operation | Target::MaintenanceLease));
            let read = if has_response_profile {
                let response_route = if created_session {
                    routes
                        .values()
                        .find(|route| route.target == Target::WebRtcSession)
                        .expect("registered WebRTC session resource")
                } else if let Some(target) = created_account_member {
                    routes
                        .values()
                        .find(|route| route.target == target)
                        .expect("registered account member")
                } else if created_voice {
                    routes
                        .values()
                        .find(|route| route.target == Target::SpeechVoice)
                        .expect("registered speech voice resource")
                } else {
                    route
                };
                Content::new(Some(Ref::new(format!(
                    "{mount}/schemas/{}/",
                    schema::response_name(response_route)
                ))))
            } else {
                Content::new(Some(Object::with_type(Type::Object)))
            };
            if route.target == Target::StatusStream {
                result = result
                    .description("RFC 6455 read-only status. Negotiate rptadv.status.v1 over the authenticated loopback HTTPS listener.")
                    .header("Sec-WebSocket-Protocol", Header::new(Object::with_type(Type::String)));
                op = op.response(
                    "426",
                    ResponseBuilder::new()
                        .description(
                            "Upgrade required. The HAL response links to the scoped snapshot.",
                        )
                        .content(
                            "application/hal+json",
                            Content::new(Some(Ref::from_schema_name("ManagementError"))),
                        )
                        .build(),
                );
                op = op.parameter(parameter(
                    "meter_hz",
                    ParameterIn::Query,
                    false,
                    "Maximum rate for changed meter readings. 1, 2, 5, 10 or 15. Default is 15.",
                    Type::Integer,
                ));
            } else if success != "204" {
                result = result.content(media(route), read);
            }
            if status_capture {
                for (name, desc, ty) in [
                    (
                        "site",
                        "Use true to include the site. The site is the default when no scope is supplied.",
                        Type::Boolean,
                    ),
                    (
                        "port",
                        "Repeat once per selected canonical resource UUID.",
                        Type::String,
                    ),
                    (
                        "all_ports",
                        "Use true to include the site and all visible ports. Cannot be combined with port.",
                        Type::Boolean,
                    ),
                    (
                        "topics",
                        "Comma-separated topic names. Default includes applicable state. meters is opt-in.",
                        Type::String,
                    ),
                ] {
                    op = op.parameter(parameter(name, ParameterIn::Query, false, desc, ty));
                }
            }
            if route.target == Target::StatusSnapshot {
                for (name, desc, ty) in [
                    (
                        "cursor",
                        "Opaque snapshot continuation from the next HAL link.",
                        Type::String,
                    ),
                    (
                        "page",
                        "Continuation page from the next HAL link.",
                        Type::Integer,
                    ),
                ] {
                    op = op.parameter(parameter(name, ParameterIn::Query, false, desc, ty));
                }
                op = op.response(
                    "410",
                    ResponseBuilder::new()
                        .description("Snapshot expired. The HAL response links to a fresh capture.")
                        .content(
                            "application/hal+json",
                            Content::new(Some(Ref::from_schema_name("ManagementError"))),
                        )
                        .build(),
                );
            }
            if (name == "GET"
                && !status_capture
                && !browser_signaling
                && !access
                && !matches!(route.target, Target::RadioPreviews(_)))
                || (radio_preview && matches!(name, "PUT" | "PATCH"))
                || (commissioning && name != "DELETE")
                || (speech_voice && name != "DELETE")
                || (route.target == Target::VoiceMessage && name != "DELETE")
                || (account_member && name != "DELETE")
                || created_account_member.is_some()
            {
                result = result.header("ETag", Header::new(Object::with_type(Type::String)));
            }
            if name == "POST" && route.target != Target::WebRtcCandidates {
                result = result.header("Location", Header::new(Object::with_type(Type::String)));
            }
            let result = result.build();
            if name == "PUT" && (route.target == Target::MaintenanceLease || radio_preview) {
                op = op.response("201", result.clone());
            }
            if name == "POST" && route.target == Target::CommissioningSession {
                op = op.response("201", result.clone());
            }
            op = op.response(success, result);
            for error in errors {
                if error == Fault::MailboxFull
                    && !(route.target == Target::VoiceDeposits && name == "POST")
                {
                    continue;
                }
                let status = error.wire().0.as_u16().to_string();
                if browser_signaling
                    && matches!(
                        error,
                        Fault::PreconditionFailed | Fault::PreconditionRequired
                    )
                {
                    continue;
                }
                if name == "GET"
                    && !((browser_signaling || radio_preview || commissioning)
                        && error == Fault::Gone)
                    && !matches!(
                        error,
                        Fault::Malformed
                            | Fault::Forbidden
                            | Fault::Missing
                            | Fault::Method
                            | Fault::Accept
                            | Fault::Unavailable
                    )
                {
                    continue;
                }
                let account_conflict = match (route.target, name, error) {
                    (Target::AccessUsers, "POST", Fault::Conflict) => Some(
                        "An existing or concurrent account conflicts. Error account_exists identifies an occupied Linux username.",
                    ),
                    (Target::AccessUser, "DELETE", Fault::Conflict) => Some(
                        "Account deletion conflicts. Error last_account identifies the final account.",
                    ),
                    _ => None,
                };
                if let Some(description) = account_conflict {
                    op = op.response(
                        &status,
                        ResponseBuilder::new()
                            .description(description)
                            .content(
                                "application/hal+json",
                                Content::new(Some(Ref::from_schema_name("ManagementError"))),
                            )
                            .build(),
                    );
                } else {
                    op = op.response(&status, Ref::from_response_name(&status));
                }
            }
            if name == "GET"
                && matches!(
                    route.target,
                    Target::Collection(_) | Target::Peers | Target::Calls
                )
            {
                for q in ["offset", "limit"] {
                    op = op.parameter(parameter(
                        q,
                        ParameterIn::Query,
                        false,
                        "Window of embedded collection members",
                        Type::Integer,
                    ));
                }
            }
            if route.target == Target::WebRtcSession && name == "DELETE" {
                op = op.parameter(parameter(
                    "ice_generation",
                    ParameterIn::Query,
                    true,
                    "Canonical decimal generation from the close link of the current session.",
                    Type::String,
                ));
            }
            if name != "GET"
                && !browser_signaling
                && (!access || account_member)
                && (!mailbox || route.target == Target::VoiceMessage)
                && !created_voice
                && route.target != Target::Commissioning
            {
                let create = name == "PUT"
                    && (radio_preview
                        || matches!(route.target, Target::Operation | Target::MaintenanceLease));
                op = op.parameter(parameter(
                    "If-Match",
                    ParameterIn::Header,
                    !create,
                    "Current strong validator for the exact canonical target",
                    Type::String,
                ));
                if create {
                    op = op.parameter(parameter(
                        "If-None-Match",
                        ParameterIn::Header,
                        false,
                        "Use * for first creation instead of If-Match",
                        Type::String,
                    ));
                }
            }
            if matches!(name, "POST" | "PUT" | "PATCH") {
                let (content, profile) = if name == "PATCH" {
                    ("application/json-patch+json", "json-patch".to_owned())
                } else {
                    ("application/hal+json", schema::name(route, name == "POST"))
                };
                op = op.request_body(Some(
                    RequestBodyBuilder::new()
                        .required(Some(Required::True))
                        .content(
                            content,
                            if (access || mailbox) && name != "PATCH" {
                                Content::new(Some(Object::with_type(Type::Object)))
                            } else {
                                Content::new(Some(Ref::new(format!("{mount}/schemas/{profile}/"))))
                            },
                        )
                        .build(),
                ));
            }
            item = item.operation(method, op);
        }
        paths = paths.path(&route.path, item.build());
    }
    api.paths = paths.build();
    let mut document = serde_json::to_value(api).expect("serializable OpenAPI document");
    document["x-rptadv-status-stream"] = super::status::profile(true)?;
    voice_messaging_schema(&mut document);
    Ok(document)
}

fn voice_messaging_schema(api: &mut Value) {
    use serde_json::json;
    let paths = &mut api["paths"];
    if !paths
        .as_object()
        .is_some_and(|paths| paths.contains_key("/voice-messaging/sessions/"))
    {
        return;
    }
    paths["/voice-messaging/sessions/"]["get"]["responses"]["200"]["content"]["application/hal+json"]
        ["schema"] = json!({
        "type":"object", "required":["_links","unread_count"], "properties":{
            "_links":{"type":"object"},
            "unread_count":{"type":"integer","minimum":0}
        }
    });
    let pcm = json!({
        "type":"string",
        "contentEncoding":"base64",
        "description":"Signed 16-bit little-endian mono PCM at 8000 Hz."
    });
    for (path, method, schema) in [
        (
            "/voice-messaging/sessions/",
            "post",
            json!({
                "type":"object", "additionalProperties":false,
                "description":"Open the authenticated browser account's own mailbox. Send an empty object."
            }),
        ),
        (
            "/voice-messaging/sessions/{session}/deposits/",
            "post",
            json!({
                "type":"object","required":["number","pcm_s16le_8000"],"properties":{
                    "number":{"type":"string","pattern":"^[0-9]+$"},"pcm_s16le_8000":pcm.clone()
                }
            }),
        ),
        (
            "/voice-messaging/announcements/",
            "post",
            json!({
                "type":"object","required":["minutes"],
                "oneOf":[{"required":["pcm_s16le_48000"]},{"required":["pcm_s16le_8000"]}],
                "properties":{
                    "port":{"type":"string","format":"uuid"},"member":{"type":"string","format":"uuid"},
                    "minutes":{"type":"integer","minimum":1,"maximum":4294967295u64},
                    "pcm_s16le_48000":{"type":"string","contentEncoding":"base64","maxLength":super::voicemail::ANNOUNCEMENT_BASE64_MAX,
                        "description":"Signed 16-bit little-endian mono PCM at 48000 Hz, up to 45 seconds."},
                    "pcm_s16le_8000":pcm
                }
            }),
        ),
        (
            "/voice-messaging/sessions/{session}/messages/{member}/",
            "put",
            json!({
                "type":"object","required":["unread","saved"],"properties":{
                    "unread":{"type":"boolean"}, "saved":{"type":"boolean"}
                }
            }),
        ),
    ] {
        paths[path][method]["requestBody"]["content"]["application/hal+json"]["schema"] = schema;
    }
    paths["/voice-messaging/sessions/{session}/messages/{member}/audio/"]["get"]["responses"]["200"]
        ["content"]["audio/ogg"]["schema"] = json!({"type":"string","format":"binary"});
}

#[cfg(test)]
mod tests {
    use super::super::{Api, Observed};
    use super::*;

    #[test]
    fn openapi_lists_every_registered_route_method() {
        use std::collections::BTreeSet;

        let api = Api::with_service_owners("/api/v1", true, true, true, true).unwrap();
        let document = document(&api.mount, &api.routes).unwrap();
        for route in api.routes.values() {
            let methods = document["paths"][&route.path]
                .as_object()
                .unwrap()
                .keys()
                .filter(|key| key.as_str() != "parameters")
                .cloned()
                .collect::<BTreeSet<_>>();
            let registered = route
                .methods
                .iter()
                .map(|method| method.to_ascii_lowercase())
                .collect::<BTreeSet<_>>();
            assert_eq!(methods, registered, "{}", route.path);
        }
    }

    #[test]
    fn openapi_creation_describes_the_registered_member_resource() {
        let api = Api::with_access_owner("/api/v1", false, false, true).unwrap();
        let document = document(&api.mount, &api.routes).unwrap();
        for (collection, member) in [
            ("/access/users/", "/access/users/{username}/"),
            ("/access/roles/", "/access/roles/{request}/"),
            ("/access/role-groups/", "/access/role-groups/{request}/"),
        ] {
            let created = &document["paths"][collection]["post"]["responses"]["201"];
            let read = &document["paths"][member]["get"]["responses"]["200"];
            let reference = &created["content"]["application/hal+json"]["schema"]["$ref"];
            assert!(reference.is_string(), "{collection}");
            assert_eq!(
                reference, &read["content"]["application/hal+json"]["schema"]["$ref"],
                "{collection}"
            );
            assert!(created["headers"]["ETag"].is_object(), "{collection}");
            assert!(created["headers"]["Location"].is_object(), "{collection}");
        }
    }

    #[test]
    fn voice_inventory_requires_its_owner_and_describes_private_writes() {
        let disabled = Api::with_access_owner("/api/v1", false, false, true).unwrap();
        assert!(
            !disabled
                .routes
                .values()
                .any(|route| route.target.is_voice())
        );
        let enabled = Api::with_service_owners("/api/v1", false, false, true, true).unwrap();
        let doc = document(&enabled.mount, &enabled.routes).unwrap();
        let paths = &doc["paths"];
        let count = &paths["/voice-messaging/sessions/"]["get"]["responses"]["200"]["content"]["application/hal+json"]
            ["schema"];
        assert_eq!(count["properties"]["unread_count"]["type"], "integer");
        assert_eq!(count["properties"]["unread_count"]["minimum"], 0);
        let start = &paths["/voice-messaging/sessions/"]["post"]["requestBody"]["content"]["application/hal+json"]
            ["schema"];
        assert_eq!(start["type"], "object");
        assert_eq!(start["additionalProperties"], false);
        assert!(start.get("properties").is_none() && start.get("required").is_none());
        let announcement = &paths["/voice-messaging/announcements/"]["post"]["requestBody"]["content"]
            ["application/hal+json"]["schema"];
        assert_eq!(
            announcement["properties"]["pcm_s16le_48000"]["maxLength"],
            5_760_000
        );
        assert_eq!(announcement["oneOf"][0]["required"][0], "pcm_s16le_48000");
        assert_eq!(announcement["oneOf"][1]["required"][0], "pcm_s16le_8000");
        for (path, method) in [
            ("/voice-messaging/sessions/", "post"),
            ("/voice-messaging/sessions/{session}/", "delete"),
            ("/voice-messaging/sessions/{session}/deposits/", "post"),
            ("/voice-messaging/announcements/", "post"),
        ] {
            let operation = &paths[path][method];
            assert!(operation.is_object(), "missing {method} {path}");
            assert!(
                operation["parameters"].as_array().is_none_or(|parameters| {
                    parameters
                        .iter()
                        .all(|parameter| parameter["name"] != "If-Match")
                }),
                "{method} {path} advertises a validator the handler does not require"
            );
        }
        let item = &paths["/voice-messaging/sessions/{session}/messages/{member}/"];
        assert_eq!(item["patch"]["parameters"][0]["name"], "If-Match");
        assert_eq!(item["patch"]["parameters"][0]["required"], true);
        assert!(item["get"]["responses"]["200"]["headers"]["ETag"].is_object());
        let audio = &paths["/voice-messaging/sessions/{session}/messages/{member}/audio/"];
        assert_eq!(
            audio["get"]["responses"]["200"]["content"]["audio/ogg"]["schema"]["format"],
            "binary"
        );
    }

    #[test]
    fn webrtc_openapi_uses_browser_runtime_schemas_and_generation_preconditions() {
        let api = Api::with_webrtc("/api/v1", true).unwrap();
        let description = document(&api.mount, &api.routes).unwrap();
        let paths = &description["paths"];
        let collection = &paths["/webrtc/ports/{port}/sessions/"];
        let member = &paths["/webrtc/ports/{port}/sessions/{boot}/{session}/"];
        let candidates = &paths["/webrtc/ports/{port}/sessions/{boot}/{session}/candidates/"];

        assert_eq!(
            collection["post"]["responses"]["201"]["content"]["application/hal+json"]["schema"]["$ref"],
            "/api/v1/schemas/webrtc-session-response/"
        );
        assert_eq!(
            candidates["post"]["requestBody"]["content"]["application/hal+json"]["schema"]["$ref"],
            "/api/v1/schemas/webrtc-candidates-create/"
        );
        assert!(
            collection["post"]["description"]
                .as_str()
                .unwrap()
                .contains("OIDC browser principal")
        );
        assert!(member.get("patch").is_none());
        assert!(member["put"].get("parameters").is_none());
        assert_eq!(member["delete"]["parameters"][0]["name"], "ice_generation");
        assert_eq!(member["delete"]["parameters"][0]["required"], true);
        assert!(candidates["post"]["responses"]["200"].is_object());

        let live = Observed::default();
        let profile = "/profiles/webrtc-sessions/";
        let (route, params) = api
            .lookup(&format!("{}{profile}", api.mount))
            .map(|(r, _)| (r, r.match_path(profile).unwrap()))
            .unwrap();
        let profile = api.read(route, params, profile, None, &live, None).unwrap();
        assert_eq!(
            profile["_links"]["describedby"]["href"],
            "/api/v1/schemas/webrtc-sessions-response/"
        );
        assert_eq!(
            profile["_links"]["rpt:request"]["href"],
            "/api/v1/schemas/webrtc-sessions-create/"
        );
    }
}

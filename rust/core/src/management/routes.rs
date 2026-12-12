//! The HTTP resource inventory, shared by routing, HAL discovery and method descriptions.
use crate::config::resources::{
    candidate::{ResourceId, ResourceKind as Kind, ResourceRegistry, ResourceScope},
    catalog::Layout,
};
use std::collections::{BTreeMap, BTreeSet};

/// Public read view selected by the resource path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum View {
    /// Sparse editable resources.
    Configuration,
    /// Resolved public domain values.
    Effective,
    /// Runtime observations from the actual owner.
    Status,
}

impl View {
    fn segment(self) -> &'static str {
        match self {
            Self::Configuration => "configuration",
            Self::Effective => "effective",
            Self::Status => "status",
        }
    }
}

/// Resource identity independent of the storage filename.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    /// Link-only category.
    Navigation,
    /// Site or port metadata.
    Metadata,
    /// Existing fixed resource or logical section.
    Section(Kind),
    /// Ordered collection; Metadata denotes the port list.
    Collection(Kind),
    /// One existing collection member.
    Member(Kind),
    /// Existing owner's write-only credential instructions.
    Credentials(Kind),
    /// Request identified by service boot and client request UUIDs.
    Operation,
    /// Paged live protocol peers on the port.
    Peers,
    /// Paged private call lifecycles on the port.
    Calls,
    /// Port maintenance lease inventory for this boot.
    Maintenance,
    /// Conditional, connection-bound tuning lease.
    MaintenanceLease,
    /// Discover a port section's volatile radio tuning previews.
    RadioPreviews(Kind),
    /// Conditioned preview owned by one operator for the selected radio.
    RadioPreview(Kind),
    /// Compatible radio interfaces and provisional setup creation.
    Commissioning,
    /// One private, time-limited radio commissioning session.
    CommissioningSession,
    /// Discover or create authenticated WebRTC sessions on a port.
    WebRtcSessions,
    /// Read, renew, restart or close an exact WebRTC session.
    WebRtcSession,
    /// Read or submit trickled ICE candidates for a WebRTC session.
    WebRtcCandidates,
    /// Read-only operation inventory.
    Operations,
    /// Linux account roster.
    AccessUsers,
    /// One Linux account.
    AccessUser,
    /// Role roster.
    AccessRoles,
    /// One role.
    AccessRole,
    /// Role group roster.
    AccessRoleGroups,
    /// One role group.
    AccessRoleGroup,
    /// API key roster. Key material appears only when a key is first created.
    ApiKeys,
    /// Metadata and revocation for one API key.
    ApiKey,
    /// Authenticated interactive mailbox entry point.
    VoiceSessions,
    /// The private inbox and playable messages for one authenticated session.
    VoiceSession,
    /// One message belonging to the authenticated inbox.
    VoiceMessage,
    /// Owned message audio.
    VoiceAudio,
    /// Authenticated message deposits.
    VoiceDeposits,
    /// Authenticated recording of a scheduled announcement.
    VoiceAnnouncements,
    /// Installed and uploaded speech voices.
    SpeechVoices,
    /// One installed voice or managed upload.
    SpeechVoice,
    /// Installed rig model names and local serial device paths.
    RigControlOptions,
    /// Read-only change inventory.
    Changes,
    /// Durable desired selector used for explicit recovery preconditions.
    Desired,
    /// Last revision confirmed by the running process.
    Active,
    /// Durable last-known-good revision.
    LastKnownGood,
    /// Immutable scoped controller status capture.
    StatusSnapshot,
    /// Read-only WebSocket upgrade for scoped controller status.
    StatusStream,
    /// Current storage/working state.
    Storage,
    /// Observed active owner generations.
    Owners,
    /// Human-readable interface documentation.
    Docs,
    /// Controller management health.
    Health,
    /// Code-derived OpenAPI description.
    OpenApi,
    /// Description of one HAL profile.
    Profile,
    /// JSON schema for one documented authoring profile.
    Schema,
    /// Definition of a HAL extension relation.
    Relation,
}

impl Target {
    /// Whether the route manages sign-in and credentials.
    pub fn is_access(self) -> bool {
        matches!(
            self,
            Self::AccessUsers
                | Self::AccessUser
                | Self::AccessRoles
                | Self::AccessRole
                | Self::AccessRoleGroups
                | Self::AccessRoleGroup
                | Self::ApiKeys
                | Self::ApiKey
        )
    }

    /// Whether the route belongs to the private mailbox service.
    pub fn is_voice(self) -> bool {
        matches!(
            self,
            Self::VoiceSessions
                | Self::VoiceSession
                | Self::VoiceMessage
                | Self::VoiceAudio
                | Self::VoiceDeposits
                | Self::VoiceAnnouncements
        )
    }

    /// Whether the route is a volatile radio setting preview.
    pub fn is_radio_preview(self) -> bool {
        matches!(self, Self::RadioPreviews(_) | Self::RadioPreview(_))
    }

    /// Whether the route belongs to an isolated radio setup session.
    pub fn is_commissioning(self) -> bool {
        matches!(self, Self::Commissioning | Self::CommissioningSession)
    }

    /// Whether the route uses a browser-owned runtime signaling resource.
    pub fn is_webrtc(self) -> bool {
        matches!(
            self,
            Self::WebRtcSessions | Self::WebRtcSession | Self::WebRtcCandidates
        )
    }
}

const READ: &[&str] = &["GET"];
const EDIT: &[&str] = &["GET", "PUT", "PATCH"];
const MEMBER: &[&str] = &["GET", "PUT", "PATCH", "DELETE"];
const COLLECTION: &[&str] = &["GET", "PUT", "PATCH", "POST", "DELETE"];

/// One route template used by requests and interface discovery.
#[derive(Debug)]
pub struct Route {
    /// Path relative to the authenticated API mount.
    pub path: String,
    /// Public projection of an owned resource.
    pub view: Option<View>,
    /// Kind and cardinality of this path.
    pub target: Target,
    /// Stable public profile name.
    pub profile: String,
    /// Supported HTTP methods, ordered for Allow.
    pub methods: &'static [&'static str],
}

impl Route {
    fn new(path: &str, view: Option<View>, target: Target, profile: &str) -> Self {
        let methods: &'static [&'static str] = match (view, target) {
            (
                _,
                Target::AccessUsers
                | Target::AccessRoles
                | Target::AccessRoleGroups
                | Target::ApiKeys
                | Target::SpeechVoices
                | Target::Commissioning
                | Target::VoiceSessions
                | Target::VoiceDeposits
                | Target::VoiceAnnouncements
                | Target::WebRtcSessions
                | Target::WebRtcCandidates,
            ) => &["GET", "POST"],
            (
                _,
                Target::AccessUser
                | Target::AccessRole
                | Target::AccessRoleGroup
                | Target::SpeechVoice
                | Target::VoiceMessage,
            ) => MEMBER,
            (_, Target::ApiKey | Target::VoiceSession) => &["GET", "DELETE"],
            (_, Target::WebRtcSession) => &["GET", "PUT", "DELETE"],
            (_, Target::CommissioningSession) => &["GET", "POST", "DELETE"],
            (Some(View::Effective | View::Status), _) => READ,
            (_, Target::Collection(kind))
                if path.contains("{port}") && kind.is_shared_equipment() =>
            {
                MEMBER
            }
            (_, Target::Collection(_)) => COLLECTION,
            (_, Target::Member(_) | Target::MaintenanceLease | Target::RadioPreview(_)) => MEMBER,
            (_, Target::Metadata) if path.contains("{port}") => MEMBER,
            (
                _,
                Target::Metadata | Target::Section(_) | Target::Credentials(_) | Target::Operation,
            ) => EDIT,
            _ => READ,
        };
        Self {
            path: path.to_owned(),
            view,
            target,
            profile: profile.to_owned(),
            methods,
        }
    }

    /// HAL relation name for a concrete child, independent of its physical URL nesting.
    pub fn relation(&self) -> &str {
        match self.target {
            Target::Collection(Kind::Metadata) => "ports",
            Target::Collection(kind) => match kind.profile().1 {
                Layout::Collection(path) => path.rsplit('/').next().expect("catalog collection"),
                _ => kind.as_str(),
            },
            Target::Section(Kind::EcholinkProxy) => "proxy",
            Target::Section(kind) | Target::Member(kind) => kind.as_str(),
            Target::Credentials(_) => "credentials",
            _ => &self.profile,
        }
    }

    /// Resolve a relative path strictly. UUIDs use their lowercase hyphenated encoding.
    pub fn match_path<'a>(&self, path: &'a str) -> Option<Parameters<'a>> {
        let mut actual = path.split('/');
        let mut params = Parameters::default();
        for part in self.path.split('/') {
            let segment = actual.next()?;
            match part {
                "{port}" => params.port = Some(canonical_id(segment)?),
                "{member}" => params.member = Some(canonical_id(segment)?),
                "{boot}" => params.boot = Some(canonical_id(segment)?),
                "{request}" | "{lease}" => params.request = Some(canonical_id(segment)?),
                "{session}" => params.session = Some(canonical_id(segment)?),
                "{username}" if linux_username(segment) => params.name = Some(segment),
                "{name}"
                    if !segment.is_empty()
                        && segment
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') =>
                {
                    params.name = Some(segment)
                }
                _ if segment != part || part.starts_with('{') => return None,
                _ => {}
            }
        }
        actual.next().is_none().then_some(params)
    }
}

/// Advertise the private setup endpoints only for a runtime with a native owner.
pub fn commissioning_routes() -> [Route; 2] {
    [
        Route::new(
            "/commissioning/",
            None,
            Target::Commissioning,
            "commissioning",
        ),
        Route::new(
            "/commissioning/{session}/",
            None,
            Target::CommissioningSession,
            "commissioning-session",
        ),
    ]
}

/// Validate the portable Debian login name accepted by account operations.
pub fn linux_username(input: &str) -> bool {
    let mut bytes = input.bytes();
    input.len() <= 32
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn canonical_id(input: &str) -> Option<ResourceId> {
    let id = input.parse::<ResourceId>().ok()?;
    (id.to_string() == input).then_some(id)
}

/// Parsed identities from a route, independent of any human-chosen key.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Parameters<'a> {
    /// Port scope when present.
    pub port: Option<ResourceId>,
    /// Named or optional account member.
    pub member: Option<ResourceId>,
    /// Operation's boot identity.
    pub boot: Option<ResourceId>,
    /// Operation's client-generated request identity.
    pub request: Option<ResourceId>,
    /// Opaque WebRTC session allocated by the current service boot.
    pub session: Option<ResourceId>,
    /// Profile, schema or relation name.
    pub name: Option<&'a str>,
}

impl Parameters<'_> {
    /// Verify the complete owner chain before resolving or exposing state.
    pub fn present(self, route: &Route, registry: &ResourceRegistry) -> bool {
        let scope = match self.port {
            Some(id) => {
                let scope = ResourceScope::Port(id);
                if registry.binding(scope, Kind::Metadata).is_none() {
                    return false;
                }
                scope
            }
            None => ResourceScope::Site(registry.site_id()),
        };
        let Some(member) = self.member else {
            return !matches!(
                route.target,
                Target::Section(Kind::EcholinkProxy) | Target::Credentials(Kind::EcholinkProxy)
            ) || registry.binding(scope, Kind::Echolink).is_some();
        };
        let kind = match route.target {
            Target::Member(kind) => kind,
            Target::Section(Kind::EcholinkProxy) | Target::Credentials(Kind::EcholinkProxy) => {
                Kind::Echolink
            }
            Target::Credentials(kind) => kind,
            _ => return false,
        };
        if inherits_members(route.view, kind) && kind.is_named() {
            members(registry, scope, kind, route.view).contains(&member)
        } else {
            registry
                .by_id(member)
                .is_some_and(|binding| binding.scope == scope && binding.kind == kind)
        }
    }
}

fn inherits_members(view: Option<View>, kind: Kind) -> bool {
    view == Some(View::Effective)
        || (view == Some(View::Status)
            && matches!(
                kind,
                Kind::Event | Kind::Sensor | Kind::Input | Kind::Alarm | Kind::Output | Kind::Fan
            ))
}

/// Return a complete ordered inventory. A port's effective named collection exposes
/// each inherited declaration until the same local key shadows it.
pub fn members(
    registry: &ResourceRegistry,
    scope: ResourceScope,
    kind: Kind,
    view: Option<View>,
) -> Vec<ResourceId> {
    if kind == Kind::Metadata {
        return registry.port_keys().map(|(_, id)| id).collect();
    }
    if !kind.is_named() {
        return registry
            .binding(scope, kind)
            .map(|b| b.id)
            .into_iter()
            .collect();
    }
    let local = registry
        .members()
        .iter()
        .filter(|(b, _)| b.kind == kind && b.scope == scope);
    if !inherits_members(view, kind) || matches!(scope, ResourceScope::Site(_)) {
        return local.map(|(b, _)| b.id).collect();
    }
    let replacements: BTreeMap<_, _> = local.clone().map(|(b, k)| (k, b.id)).collect();
    let mut inherited = BTreeSet::new();
    let mut ids = Vec::new();
    for (binding, key) in registry
        .members()
        .iter()
        .filter(|(b, _)| b.kind == kind && matches!(b.scope, ResourceScope::Site(_)))
    {
        inherited.insert(key);
        ids.push(replacements.get(key).copied().unwrap_or(binding.id));
    }
    ids.extend(
        local
            .filter(|(_, k)| !inherited.contains(k))
            .map(|(b, _)| b.id),
    );
    ids
}

/// Construct the documented method and route matrix from the working resource catalog.
pub fn inventory() -> BTreeMap<String, Route> {
    inventory_with_webrtc(false)
}

/// Extend the stable route inventory when a live WebRTC signaling owner is installed.
pub fn inventory_with_webrtc(webrtc: bool) -> BTreeMap<String, Route> {
    inventory_with_live_owners(webrtc, false)
}

/// Advertise only the temporary runtime resources backed by this service.
pub fn inventory_with_live_owners(webrtc: bool, preview: bool) -> BTreeMap<String, Route> {
    inventory_with_access(webrtc, preview, false)
}

/// Include the managed access resources only when a service owner is configured.
pub fn inventory_with_access(webrtc: bool, preview: bool, access: bool) -> BTreeMap<String, Route> {
    inventory_with_voice(webrtc, preview, access, false)
}

/// Inventory with an installed private browser mailbox owner.
pub fn inventory_with_voice(
    webrtc: bool,
    preview: bool,
    access: bool,
    voice: bool,
) -> BTreeMap<String, Route> {
    let mut routes = BTreeMap::new();
    let mut add = |path: &str, view, target, profile: &str| {
        routes.insert(path.to_owned(), Route::new(path, view, target, profile));
    };
    for (path, target, profile) in [
        ("/", Target::Navigation, "api"),
        ("/operations/", Target::Operations, "operations"),
        (
            "/maintenance/ports/{port}/",
            Target::Maintenance,
            "maintenance",
        ),
        (
            "/maintenance/ports/{port}/{boot}/{lease}/",
            Target::MaintenanceLease,
            "maintenance-lease",
        ),
        (
            "/operations/{boot}/{request}/",
            Target::Operation,
            "operation",
        ),
        ("/speech/voices/", Target::SpeechVoices, "speech-voices"),
        (
            "/rig-control/options/",
            Target::RigControlOptions,
            "rig-control-options",
        ),
        (
            "/speech/voices/{request}/",
            Target::SpeechVoice,
            "speech-voice",
        ),
        ("/changes/", Target::Changes, "changes"),
        ("/health/", Target::Health, "health"),
        ("/status/desired/", Target::Desired, "desired"),
        ("/status/active/", Target::Active, "active"),
        (
            "/status/last-known-good/",
            Target::LastKnownGood,
            "last-known-good",
        ),
        (
            "/status/snapshot/",
            Target::StatusSnapshot,
            "status-snapshot",
        ),
        ("/status/stream/", Target::StatusStream, "status-stream"),
        ("/status/storage/", Target::Storage, "storage"),
        ("/status/owners/", Target::Owners, "owners"),
        ("/docs", Target::Docs, "docs"),
        ("/openapi.json", Target::OpenApi, "openapi"),
        ("/profiles/{name}/", Target::Profile, "profile"),
        ("/schemas/{name}/", Target::Schema, "schema"),
        ("/rels/{name}/", Target::Relation, "relation"),
    ] {
        add(path, None, target, profile);
    }
    if access {
        for (path, target, profile) in [
            ("/access/users/", Target::AccessUsers, "access-users"),
            (
                "/access/users/{username}/",
                Target::AccessUser,
                "access-user",
            ),
            ("/access/roles/", Target::AccessRoles, "access-roles"),
            (
                "/access/roles/{request}/",
                Target::AccessRole,
                "access-role",
            ),
            (
                "/access/role-groups/",
                Target::AccessRoleGroups,
                "access-role-groups",
            ),
            (
                "/access/role-groups/{request}/",
                Target::AccessRoleGroup,
                "access-role-group",
            ),
            ("/access/api-keys/", Target::ApiKeys, "api-keys"),
            ("/access/api-keys/{request}/", Target::ApiKey, "api-key"),
        ] {
            add(path, None, target, profile);
        }
    }
    if voice {
        for (path, target, profile) in [
            (
                "/voice-messaging/announcements/",
                Target::VoiceAnnouncements,
                "voice-announcements",
            ),
            (
                "/voice-messaging/sessions/",
                Target::VoiceSessions,
                "voice-sessions",
            ),
            (
                "/voice-messaging/sessions/{session}/",
                Target::VoiceSession,
                "voice-session",
            ),
            (
                "/voice-messaging/sessions/{session}/messages/{member}/",
                Target::VoiceMessage,
                "voice-message",
            ),
            (
                "/voice-messaging/sessions/{session}/messages/{member}/audio/",
                Target::VoiceAudio,
                "voice-audio",
            ),
            (
                "/voice-messaging/sessions/{session}/deposits/",
                Target::VoiceDeposits,
                "voice-deposits",
            ),
        ] {
            add(path, None, target, profile);
        }
    }
    if preview {
        for (kind, section) in [
            (Kind::Interface, "interface"),
            (Kind::RxAudio, "rx/audio"),
            (Kind::TxAudio, "tx/audio"),
            (Kind::RxSignaling, "rx/signaling"),
        ] {
            let collection = format!("/configuration/ports/{{port}}/{section}/preview/");
            add(&collection, None, Target::RadioPreviews(kind), "preview");
            add(
                &format!("{collection}{{request}}/"),
                None,
                Target::RadioPreview(kind),
                "radio-preview",
            );
        }
    }
    if webrtc {
        for (path, target, profile) in [
            (
                "/webrtc/ports/{port}/sessions/",
                Target::WebRtcSessions,
                "webrtc-sessions",
            ),
            (
                "/webrtc/ports/{port}/sessions/{boot}/{session}/",
                Target::WebRtcSession,
                "webrtc-session",
            ),
            (
                "/webrtc/ports/{port}/sessions/{boot}/{session}/candidates/",
                Target::WebRtcCandidates,
                "webrtc-candidates",
            ),
        ] {
            add(path, None, target, profile);
        }
    }
    for view in [View::Configuration, View::Effective, View::Status] {
        let root = format!("/{}/", view.segment());
        add(&root, Some(view), Target::Navigation, view.segment());
        add(
            &format!("{root}ports/"),
            Some(view),
            Target::Collection(Kind::Metadata),
            "port-collection",
        );
        for (owner, site) in [("site/", true), ("ports/{port}/", false)] {
            let base = format!("{root}{owner}");
            if !site && view == View::Status {
                add(&format!("{base}peers/"), Some(view), Target::Peers, "peers");
                add(&format!("{base}calls/"), Some(view), Target::Calls, "calls");
            }
            let protocol = if site {
                "protocol-defaults"
            } else {
                "protocols"
            };
            add(
                &base,
                Some(view),
                Target::Metadata,
                if site { "site" } else { "port" },
            );
            add(
                &format!("{base}{protocol}/"),
                Some(view),
                Target::Navigation,
                "protocols",
            );
            for kind in
                Kind::catalog().filter(|k| !matches!(k, Kind::Metadata | Kind::EcholinkProxy))
            {
                if kind == Kind::Device && !site {
                    continue;
                }
                let name = kind.as_str();
                let (path, collection) = match kind.profile().1 {
                    Layout::File(file) => {
                        (format!("{base}{}/", file.trim_end_matches(".json")), false)
                    }
                    Layout::Collection(dir) => (format!("{base}{dir}/"), true),
                    Layout::Protocol => (format!("{base}{protocol}/{name}/"), !site),
                };
                let leaf = if collection {
                    add(
                        &path,
                        Some(view),
                        Target::Collection(kind),
                        &format!("{name}-collection"),
                    );
                    let member = format!("{path}{{member}}/");
                    add(&member, Some(view), Target::Member(kind), name);
                    member
                } else {
                    add(&path, Some(view), Target::Section(kind), name);
                    path
                };
                if kind == Kind::Echolink {
                    let proxy = format!("{leaf}proxy/");
                    add(
                        &proxy,
                        Some(view),
                        Target::Section(Kind::EcholinkProxy),
                        "echolink-proxy",
                    );
                    if view == View::Configuration {
                        add(
                            &format!("{proxy}credentials/"),
                            Some(view),
                            Target::Credentials(Kind::EcholinkProxy),
                            "proxy-credentials",
                        );
                    }
                }
                if view == View::Configuration
                    && matches!(
                        kind,
                        Kind::Allstarlink
                            | Kind::Echolink
                            | Kind::PhonePatch
                            | Kind::Command
                            | Kind::Mailbox
                    )
                {
                    add(
                        &format!("{leaf}credentials/"),
                        Some(view),
                        Target::Credentials(kind),
                        &format!("{name}-credentials"),
                    );
                }
            }
        }
    }
    routes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::resources::{PortKey, candidate::ResourceBinding};
    fn id(n: u8) -> ResourceId {
        format!("00000000-0000-4000-8000-{n:012x}").parse().unwrap()
    }

    #[test]
    fn device_configuration_has_one_site_owner() {
        let routes = inventory();
        assert_eq!(
            routes
                .get("/configuration/site/devices/")
                .map(|route| route.methods),
            Some(COLLECTION)
        );
        assert_eq!(
            routes
                .get("/configuration/site/devices/{member}/")
                .map(|route| route.methods),
            Some(MEMBER)
        );
        assert!(!routes.contains_key("/configuration/ports/{port}/devices/"));
        assert!(!routes.contains_key("/effective/ports/{port}/devices/{member}/"));
        assert_eq!(
            routes["/configuration/ports/{port}/outputs/"].methods,
            MEMBER
        );
        assert_eq!(
            routes["/configuration/ports/{port}/alarms/"].methods,
            COLLECTION
        );
    }

    #[test]
    fn rig_control_options_route_is_read_only() {
        let routes = inventory();
        let route = &routes["/rig-control/options/"];
        assert_eq!(route.relation(), "rig-control-options");
        assert_eq!(route.methods, &["GET"]);
    }

    #[test]
    fn private_owners_advertise_only_their_supported_routes_and_methods() {
        let base = inventory();
        let routes = inventory_with_voice(true, true, true, true);
        for route in routes.values() {
            assert_eq!(route.target.is_access(), route.path.starts_with("/access/"));
            assert_eq!(
                route.target.is_voice(),
                route.path.starts_with("/voice-messaging/")
            );
            assert_eq!(route.target.is_webrtc(), route.path.starts_with("/webrtc/"));
            assert_eq!(
                route.target.is_radio_preview(),
                route.path.contains("/preview/")
            );
        }
        for (path, methods) in [
            ("/access/users/", &["GET", "POST"][..]),
            ("/access/users/{username}/", MEMBER),
            ("/access/api-keys/{request}/", &["GET", "DELETE"]),
            ("/voice-messaging/announcements/", &["GET", "POST"]),
            ("/voice-messaging/sessions/{session}/", &["GET", "DELETE"]),
            (
                "/voice-messaging/sessions/{session}/messages/{member}/",
                MEMBER,
            ),
            (
                "/voice-messaging/sessions/{session}/messages/{member}/audio/",
                READ,
            ),
            (
                "/voice-messaging/sessions/{session}/deposits/",
                &["GET", "POST"],
            ),
            (
                "/configuration/ports/{port}/rx/audio/preview/{request}/",
                MEMBER,
            ),
        ] {
            assert_eq!(routes[path].methods, methods, "{path}");
            assert!(!base.contains_key(path));
        }
        let user = &routes["/access/users/{username}/"];
        let maximum = format!("a{}", "0".repeat(31));
        for name in ["operator_1-b", "_radio", &maximum] {
            assert_eq!(
                user.match_path(&format!("/access/users/{name}/"))
                    .unwrap()
                    .name,
                Some(name)
            );
        }
        let oversized = format!("{maximum}x");
        for name in [
            "",
            "Radio",
            "1radio",
            "one two",
            "radio.extra",
            "{username}",
            &oversized,
        ] {
            assert!(user.match_path(&format!("/access/users/{name}/")).is_none());
        }
        let session = id(10);
        let member = id(11);
        let item = &routes["/voice-messaging/sessions/{session}/messages/{member}/"];
        let path = format!("/voice-messaging/sessions/{session}/messages/{member}/");
        let parsed = item.match_path(&path).unwrap();
        assert_eq!(
            (parsed.session, parsed.member),
            (Some(session), Some(member))
        );
        assert!(item.match_path(path.trim_end_matches('/')).is_none());
        assert!(item.match_path(&format!("{path}extra")).is_none());

        let profile = &routes["/profiles/{name}/"];
        assert_eq!(
            profile.match_path("/profiles/radio-2/").unwrap().name,
            Some("radio-2")
        );
        for path in ["/profiles//", "/profiles/Radio/", "/profiles/word_space/"] {
            assert!(profile.match_path(path).is_none());
        }
    }

    #[test]
    fn scoped_members_keep_inherited_order_and_reject_shadowed_ids() {
        let site = id(1);
        let port = id(2);
        let site_scope = ResourceScope::Site(site);
        let port_scope = ResourceScope::Port(port);
        let kind = Kind::Input;
        let input = |scope, sequence, name| {
            (
                ResourceBinding {
                    id: id(sequence),
                    scope,
                    kind,
                },
                PortKey::new(name),
            )
        };
        let registry = ResourceRegistry::with_members(
            site,
            &[(port, PortKey::new("local"))],
            &[],
            &[
                input(site_scope, 10, "shared"),
                input(site_scope, 11, "site-only"),
                input(port_scope, 12, "shared"),
                input(port_scope, 13, "port-only"),
                (
                    ResourceBinding {
                        id: id(14),
                        scope: site_scope,
                        kind: Kind::Mailbox,
                    },
                    PortKey::new("100"),
                ),
                (
                    ResourceBinding {
                        id: id(15),
                        scope: port_scope,
                        kind: Kind::Mailbox,
                    },
                    PortKey::new("200"),
                ),
            ],
        )
        .unwrap();
        assert_eq!(
            members(&registry, site_scope, kind, Some(View::Effective)),
            [id(10), id(11)]
        );
        assert_eq!(
            members(&registry, port_scope, Kind::Mailbox, Some(View::Status)),
            [id(15)]
        );
        let routes = inventory();
        for view in [View::Configuration, View::Effective, View::Status] {
            let inherited = view != View::Configuration;
            let expected = if inherited {
                vec![id(12), id(11), id(13)]
            } else {
                vec![id(12), id(13)]
            };
            assert_eq!(members(&registry, port_scope, kind, Some(view)), expected);
            let route = &routes[&format!("/{}/ports/{{port}}/inputs/{{member}}/", view.segment())];
            for (sequence, visible) in [(10, false), (11, inherited), (12, true), (13, true)] {
                let params = Parameters {
                    port: Some(port),
                    member: Some(id(sequence)),
                    ..Default::default()
                };
                assert_eq!(params.present(route, &registry), visible);
                let foreign = Parameters {
                    port: Some(id(3)),
                    ..params
                };
                assert!(!foreign.present(route, &registry));
            }
        }
    }

    #[test]
    fn webrtc_route_inventory_requires_live_support_and_exact_session_paths() {
        let collection = "/webrtc/ports/{port}/sessions/";
        let member = "/webrtc/ports/{port}/sessions/{boot}/{session}/";
        let candidates = "/webrtc/ports/{port}/sessions/{boot}/{session}/candidates/";
        assert!(!inventory().contains_key(collection));
        let routes = inventory_with_webrtc(true);
        assert_eq!(routes[collection].methods, &["GET", "POST"]);
        assert_eq!(routes[member].methods, &["GET", "PUT", "DELETE"]);
        assert_eq!(routes[candidates].methods, &["GET", "POST"]);

        let (port, boot, session) = (id(2), id(3), id(10));
        let key = format!("/webrtc/ports/{port}/sessions/{boot}/{session}/");
        let parsed = routes[member].match_path(&key).unwrap();
        assert_eq!(parsed.port, Some(port));
        assert_eq!(parsed.boot, Some(boot));
        assert_eq!(parsed.session, Some(session));
        assert_eq!(
            routes[candidates].match_path(&format!("{key}candidates/")),
            Some(parsed)
        );
        let uppercase = session.to_string().to_ascii_uppercase();
        let noncanonical = format!("/webrtc/ports/{port}/sessions/{boot}/{uppercase}/");
        assert!(routes[member].match_path(&noncanonical).is_none());
    }

    #[test]
    fn canonical_routes_enforce_the_complete_registered_owner_chain() {
        let site = id(1);
        let port = id(2);
        let other = id(3);
        let echo = id(10);
        let phone = id(11);
        let child = id(12);
        let registry = ResourceRegistry::new(
            site,
            &[
                (port, PortKey::new("../private/owner")),
                (other, PortKey::new("Other")),
            ],
            &[
                ResourceBinding {
                    id: echo,
                    scope: ResourceScope::Port(port),
                    kind: Kind::Echolink,
                },
                ResourceBinding {
                    id: phone,
                    scope: ResourceScope::Port(port),
                    kind: Kind::PhonePatch,
                },
                ResourceBinding {
                    id: child,
                    scope: ResourceScope::Port(port),
                    kind: Kind::EcholinkProxy,
                },
            ],
        )
        .unwrap();
        let routes = inventory();
        for r in routes.values() {
            assert_eq!(r.methods.first(), Some(&"GET"));
            if r.target == Target::SpeechVoices {
                assert_eq!(r.methods, &["GET", "POST"]);
                assert_eq!(routes["/speech/voices/{request}/"].methods, MEMBER);
            } else if r.methods.contains(&"POST") {
                assert!(r.methods.contains(&"DELETE"));
            }
            assert_eq!(r.methods.contains(&"PATCH"), r.methods.contains(&"PUT"));
            if matches!(r.view, Some(View::Effective | View::Status)) {
                assert_eq!(r.methods, READ);
            }
        }
        let config = "/configuration/ports/{port}/";
        for (path, relation) in [
            ("/configuration/ports/".to_owned(), "ports"),
            (format!("{config}telemetry/announcements/"), "announcements"),
            (format!("{config}protocols/echolink/"), "echolink"),
            (
                format!("{config}protocols/echolink/{{member}}/"),
                "echolink",
            ),
            (
                format!("{config}protocols/echolink/{{member}}/proxy/"),
                "proxy",
            ),
            (
                format!("{config}protocols/phone-patch/{{member}}/credentials/"),
                "credentials",
            ),
        ] {
            assert_eq!(routes[&path].relation(), relation);
        }
        let default_proxy = &routes["/configuration/site/protocol-defaults/echolink/proxy/"];
        let site_registry = ResourceRegistry::new(
            site,
            &[],
            &[ResourceBinding {
                id: id(17),
                scope: ResourceScope::Site(site),
                kind: Kind::Echolink,
            }],
        )
        .unwrap();
        assert!(!Parameters::default().present(default_proxy, &registry));
        assert!(Parameters::default().present(default_proxy, &site_registry));
        assert_eq!(
            members(
                &registry,
                ResourceScope::Site(site),
                Kind::Metadata,
                Some(View::Status)
            ),
            [port, other]
        );
        assert_eq!(
            members(
                &registry,
                ResourceScope::Port(port),
                Kind::Echolink,
                Some(View::Effective)
            ),
            [echo]
        );
        let account = Parameters {
            port: Some(port),
            member: Some(phone),
            ..Default::default()
        };
        assert!(account.present(
            &routes[&format!("{config}protocols/phone-patch/{{member}}/credentials/")],
            &registry
        ));
        assert!(account.present(
            &routes["/effective/ports/{port}/protocols/phone-patch/{member}/"],
            &registry
        ));
        assert!(!account.present(&routes[config], &registry));
        let route = &routes["/configuration/ports/{port}/protocols/echolink/{member}/proxy/"];
        assert_eq!(route.methods, EDIT);
        for (owner, member, exists) in [
            (port, echo, true),
            (port, phone, false),
            (other, echo, false),
            (port, child, false),
        ] {
            let path = format!("/configuration/ports/{owner}/protocols/echolink/{member}/proxy/");
            assert_eq!(
                route.match_path(&path).unwrap().present(route, &registry),
                exists
            );
        }
        let noncanonical = format!(
            "/configuration/ports/{port}/protocols/echolink/{}/proxy/",
            echo.to_string().to_uppercase()
        );
        assert!(route.match_path(&noncanonical).is_none());
        assert!(route.match_path(&route.path).is_none());
        for k in ["allstarlink", "echolink", "phone-patch"] {
            let path = format!("/configuration/ports/{{port}}/protocols/{k}/");
            assert!(routes[&path].methods.contains(&"POST"));
            let p = Parameters {
                port: Some(other),
                ..Default::default()
            };
            assert!(p.present(&routes[&path], &registry));
        }
        assert!(
            !routes
                .keys()
                .any(|k| k.contains("protocols/echolink-proxy"))
        );
    }
}

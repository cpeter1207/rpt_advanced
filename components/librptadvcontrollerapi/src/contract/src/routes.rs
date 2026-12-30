//! The HTTP resource inventory, shared by routing, HAL discovery and method descriptions.
use crate::resource::{Layout, ResourceId, ResourceKind as Kind};
use std::collections::BTreeMap;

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

/// Prefer a literal route before matching canonical identifiers in templates.
pub fn lookup<'a, 'b>(
    mount: &str,
    routes: &'a BTreeMap<String, Route>,
    path: &'b str,
) -> Option<(&'a Route, Parameters<'b>)> {
    let relative = path.strip_prefix(mount)?;
    if let Some(r) = routes.get(relative).filter(|r| !r.path.contains('{')) {
        return Some((r, Parameters::default()));
    }
    routes
        .values()
        .find_map(|r| Some((r, r.match_path(relative)?)))
}

#[cfg(test)]
#[path = "tests/routes.rs"]
mod tests;

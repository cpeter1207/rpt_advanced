//! Stable public identifiers and the format-1 resource inventory.
use std::{fmt, str::FromStr};
use uuid::Uuid;

/// Stable resource identity assigned by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceId(Uuid);

impl ResourceId {
    /// Typed UUID for descriptor-relative immutable and journal operations.
    pub fn uuid(self) -> Uuid {
        self.0
    }
}

impl From<Uuid> for ResourceId {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl FromStr for ResourceId {
    type Err = InvalidResourceId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(text)
            .map(Self)
            .map_err(|_| InvalidResourceId)
    }
}

impl fmt::Display for ResourceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// An invalid UUID, with the supplied text omitted from diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidResourceId;

impl fmt::Display for InvalidResourceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("resource ID must be a UUID")
    }
}

impl std::error::Error for InvalidResourceId {}

/// Kinds accepted by the modular section envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResourceKind {
    /// Scope identity metadata and common settings.
    Metadata,
    /// General radio settings.
    Radio,
    /// Receive audio.
    RxAudio,
    /// Receive signaling.
    RxSignaling,
    /// Transmit audio.
    TxAudio,
    /// Transmit signaling.
    TxSignaling,
    /// The radio interface.
    Interface,
    /// Protocol-neutral peer audio.
    PeerAudio,
    /// Radio control.
    Control,
    /// Remote-base memories.
    Memories,
    /// Remote-base scan lists.
    ScanLists,
    /// AllStarLink defaults or an explicit instance.
    Allstarlink,
    /// EchoLink defaults or an explicit instance.
    Echolink,
    /// Phone-patch defaults or an explicit instance.
    PhonePatch,
    /// command resource.
    Command,
    /// limits resource.
    Limits,
    /// power resource.
    Power,
    /// event resource.
    Event,
    /// macro resource.
    Macro,
    /// message resource.
    Message,
    /// Scalar speech, Morse, ducking and clock defaults for this scope.
    TelemetrySettings,
    /// Named periodic identification recipe.
    Identifier,
    /// Named release announcement.
    Announcement,
    /// Named composable tail.
    Tail,
    /// Named receiver or peer courtesy.
    Courtesy,
    /// Site-owned physical device settings.
    Device,
    /// sensor resource.
    Sensor,
    /// input resource.
    Input,
    /// output resource.
    Output,
    /// alarm resource.
    Alarm,
    /// fan resource.
    Fan,
    /// mailbox resource.
    Mailbox,
    /// permanent-group resource.
    PermanentGroup,
    /// echolink-proxy resource.
    EcholinkProxy,
}

impl ResourceKind {
    /// Protocols with independently optional account resources.
    pub const PROTOCOLS: [Self; 3] = [Self::Allstarlink, Self::Echolink, Self::PhonePatch];

    /// Identify protocol defaults and instances using the candidate's presence rules.
    pub fn is_protocol(self) -> bool {
        Self::PROTOCOLS.contains(&self)
    }
}

#[derive(Clone, Copy)]
pub enum Layout {
    File(&'static str),
    Collection(&'static str),
    Protocol,
}

/// Format-1 resource names and layouts in discovery order.
pub const PROFILES: &[(ResourceKind, &str, Layout)] = &[
    (
        ResourceKind::Metadata,
        "metadata",
        Layout::File("metadata.json"),
    ),
    (ResourceKind::Radio, "radio", Layout::File("radio.json")),
    (
        ResourceKind::RxAudio,
        "rx-audio",
        Layout::File("rx/audio.json"),
    ),
    (
        ResourceKind::RxSignaling,
        "rx-signaling",
        Layout::File("rx/signaling.json"),
    ),
    (
        ResourceKind::TxAudio,
        "tx-audio",
        Layout::File("tx/audio.json"),
    ),
    (
        ResourceKind::TxSignaling,
        "tx-signaling",
        Layout::File("tx/signaling.json"),
    ),
    (
        ResourceKind::Interface,
        "interface",
        Layout::File("interface.json"),
    ),
    (
        ResourceKind::PeerAudio,
        "peer-audio",
        Layout::File("peer-audio.json"),
    ),
    (
        ResourceKind::Control,
        "control",
        Layout::File("control.json"),
    ),
    (
        ResourceKind::Memories,
        "memories",
        Layout::File("memories.json"),
    ),
    (
        ResourceKind::ScanLists,
        "scan-lists",
        Layout::File("scan-lists.json"),
    ),
    (
        ResourceKind::Command,
        "command",
        Layout::File("command/settings.json"),
    ),
    (ResourceKind::Limits, "limits", Layout::File("limits.json")),
    (ResourceKind::Power, "power", Layout::File("power.json")),
    (ResourceKind::Allstarlink, "allstarlink", Layout::Protocol),
    (ResourceKind::Echolink, "echolink", Layout::Protocol),
    (ResourceKind::PhonePatch, "phone-patch", Layout::Protocol),
    (
        ResourceKind::EcholinkProxy,
        "echolink-proxy",
        Layout::Protocol,
    ),
    (
        ResourceKind::Event,
        "event",
        Layout::Collection("schedule/events"),
    ),
    (
        ResourceKind::Macro,
        "macro",
        Layout::Collection("command/macros"),
    ),
    (
        ResourceKind::Message,
        "message",
        Layout::Collection("telemetry/messages"),
    ),
    (
        ResourceKind::TelemetrySettings,
        "telemetry-settings",
        Layout::File("telemetry/settings.json"),
    ),
    (
        ResourceKind::Identifier,
        "identifier",
        Layout::Collection("telemetry/identifiers"),
    ),
    (
        ResourceKind::Announcement,
        "announcement",
        Layout::Collection("telemetry/announcements"),
    ),
    (
        ResourceKind::Tail,
        "tail",
        Layout::Collection("telemetry/tails"),
    ),
    (
        ResourceKind::Courtesy,
        "courtesy",
        Layout::Collection("telemetry/courtesies"),
    ),
    (
        ResourceKind::Sensor,
        "sensor",
        Layout::Collection("sensors"),
    ),
    (
        ResourceKind::Device,
        "device",
        Layout::Collection("devices"),
    ),
    (ResourceKind::Input, "input", Layout::Collection("inputs")),
    (
        ResourceKind::Output,
        "output",
        Layout::Collection("outputs"),
    ),
    (ResourceKind::Alarm, "alarm", Layout::Collection("alarms")),
    (ResourceKind::Fan, "fan", Layout::Collection("fans")),
    (
        ResourceKind::Mailbox,
        "mailbox",
        Layout::Collection("mailboxes"),
    ),
    (
        ResourceKind::PermanentGroup,
        "permanent-group",
        Layout::Collection("permanent-groups"),
    ),
];

impl ResourceKind {
    /// Iterate the complete format-1 resource inventory in discovery order.
    pub fn catalog() -> impl Iterator<Item = Self> {
        PROFILES.iter().map(|(kind, _, _)| *kind)
    }

    /// Canonical wire name and path layout.
    pub fn profile(self) -> (&'static str, Layout) {
        let (_, name, layout) = PROFILES
            .iter()
            .find(|(kind, _, _)| *kind == self)
            .expect("every supported kind has one profile");
        (name, *layout)
    }
    /// Canonical envelope kind.
    pub fn as_str(self) -> &'static str {
        self.profile().0
    }
    /// Decode the exact resource kind from a wire name.
    pub fn from_wire(name: &str) -> Option<Self> {
        PROFILES
            .iter()
            .find(|(_, n, _)| *n == name)
            .map(|(kind, _, _)| *kind)
    }
    /// Repeatable member whose stable local key belongs to the registry.
    pub fn is_named(self) -> bool {
        matches!(self.profile().1, Layout::Collection(_))
    }
    /// New physical equipment belongs to the site. Ports own their alarm overrides.
    pub fn is_shared_equipment(self) -> bool {
        matches!(
            self,
            Self::Device | Self::Input | Self::Output | Self::Sensor | Self::Fan
        )
    }

    /// Port-local protocol and child presence does not create an ordinary slot.
    pub fn has_optional_presence(self) -> bool {
        self.is_protocol() || self == Self::EcholinkProxy || self.is_named()
    }
}

//! Protocol-qualified peers; operator dial aliases are not their real identities.
use std::fmt;

/// Protocol namespace for a direct peer's real address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u32)]
pub enum ProtocolId {
    /// AllStarLink IAX radio link.
    AllStarLink = 1,
    /// EchoLink account/QSO.
    EchoLink = 2,
    /// Private telephone call, without a public node/dial alias.
    Phone = 3,
    /// WebRTC application session owned by the local controller.
    WebRtc = 4,
}

/// An invalid real identity or reserved operator alias.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdentityError;
impl fmt::Display for IdentityError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str("invalid peer identity")
    }
}
impl std::error::Error for IdentityError {}

/// Canonical identity, scoped by its owner to a local node and connection generation.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerIdentity {
    protocol: ProtocolId,
    address: PeerAddress,
}

/// A public protocol node or a private opaque call; these namespaces never alias.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PeerAddress {
    /// Canonical decimal protocol node number.
    Node(String),
    /// Locally assigned opaque phone call token.
    PhoneCall(super::PhoneCallId),
    /// An opaque WebRTC session, with no operator dial spelling or topology route.
    WebRtc(uuid::Uuid),
}
impl PeerIdentity {
    /// Parse a real protocol identity, never a prefixed operator dial alias.
    pub fn parse(protocol: ProtocolId, node: &str) -> Result<Self, IdentityError> {
        if protocol != ProtocolId::Phone && !super::decimal_identity(node) {
            return Err(IdentityError);
        }
        let address = match protocol {
            ProtocolId::AllStarLink => PeerAddress::Node(node.to_owned()),
            ProtocolId::EchoLink => PeerAddress::Node(positive_id(node)?.to_string()),
            ProtocolId::Phone => PeerAddress::PhoneCall(node.parse()?),
            ProtocolId::WebRtc => return Err(IdentityError),
        };
        Ok(Self { protocol, address })
    }
    /// Bind a locally issued WebRTC session identity.
    pub fn webrtc(session: uuid::Uuid) -> Self {
        Self {
            protocol: ProtocolId::WebRtc,
            address: PeerAddress::WebRtc(session),
        }
    }
    /// The opaque media binding of a local WebRTC session.
    pub fn webrtc_binding(&self) -> Option<uuid::Uuid> {
        match self.address {
            PeerAddress::WebRtc(session) => Some(session),
            _ => None,
        }
    }
    /// Resolve the reserved EchoLink dial range before any AllStar directory lookup.
    pub fn from_operator(alias: &str) -> Result<Self, IdentityError> {
        let address = Self::operator_target(alias)?;
        Ok(match address {
            Some(echo) => Self {
                protocol: ProtocolId::EchoLink,
                address: PeerAddress::Node(echo.to_string()),
            },
            None => Self {
                protocol: ProtocolId::AllStarLink,
                address: PeerAddress::Node(alias.to_owned()),
            },
        })
    }
    /// Limit an existing operator alias to one canonical network protocol when requested.
    pub(crate) fn matches_protocol(alias: &str, protocol: Option<ProtocolId>) -> bool {
        match protocol {
            None => true,
            Some(ProtocolId::AllStarLink) => matches!(Self::operator_target(alias), Ok(None)),
            Some(ProtocolId::EchoLink) => matches!(Self::operator_target(alias), Ok(Some(_))),
            Some(_) => false,
        }
    }
    /// Validate a borrowed operator operand without allocating a copy of its spelling.
    pub(crate) fn operator_target(alias: &str) -> Result<Option<u32>, IdentityError> {
        if alias.starts_with('3') && alias.len() >= 7 {
            EchoAlias::parse(alias).map(Some)
        } else if super::decimal_identity(alias) {
            Ok(None)
        } else {
            Err(IdentityError)
        }
    }
    /// Resolve one active ingress mute target without giving WebRTC a dial identity.
    pub(crate) fn mute_target(value: &str) -> Result<Self, IdentityError> {
        let Some(binding) = value.strip_prefix("webrtc:") else {
            return Self::from_operator(value);
        };
        let id = uuid::Uuid::parse_str(binding).map_err(|_| IdentityError)?;
        if id.to_string() != binding {
            return Err(IdentityError);
        }
        Ok(Self::webrtc(id))
    }
    /// Canonical control/configuration key before duplicate, access or retry
    /// comparisons. AllStar spellings are retained; Echo aliases are reversible.
    pub fn canonical_operator(alias: &str) -> Result<String, IdentityError> {
        Self::from_operator(alias)
            .and_then(|identity| identity.operator_alias().ok_or(IdentityError))
    }
    /// The protocol namespace, independent of numeric collisions.
    pub fn protocol(&self) -> ProtocolId {
        self.protocol
    }
    /// Typed address; a phone is never represented as a numeric node.
    pub fn address(&self) -> &PeerAddress {
        &self.address
    }
    /// Real decimal identity when this protocol has a node namespace.
    pub fn node(&self) -> Option<&str> {
        match &self.address {
            PeerAddress::Node(node) => Some(node),
            PeerAddress::PhoneCall(_) | PeerAddress::WebRtc(_) => None,
        }
    }
    /// Opaque call identity, absent for public protocol nodes.
    pub fn call_id(&self) -> Option<super::PhoneCallId> {
        match self.address {
            PeerAddress::PhoneCall(call) => Some(call),
            PeerAddress::Node(_) | PeerAddress::WebRtc(_) => None,
        }
    }
    /// Canonical copied provider metadata spelling, never an authorization identity.
    pub fn wire_identity(&self) -> String {
        match &self.address {
            PeerAddress::Node(node) => node.clone(),
            PeerAddress::PhoneCall(call) => call.to_string(),
            PeerAddress::WebRtc(session) => session.to_string(),
        }
    }
    /// Canonical dial spelling; all aliases for one EchoLink ID normalize here.
    pub fn operator_alias(&self) -> Option<String> {
        match (self.protocol, &self.address) {
            (ProtocolId::AllStarLink, PeerAddress::Node(node)) => Some(node.clone()),
            (ProtocolId::EchoLink, PeerAddress::Node(node)) => Some(format!("3{node:0>6}")),
            _ => None,
        }
    }
}

/// Reversible ASL-style EchoLink alias: `3` plus at least six real-ID digits.
pub struct EchoAlias;
impl EchoAlias {
    /// Reject malformed/zero/overflowing aliases without falling through to ASL.
    pub fn parse(digits: &str) -> Result<u32, IdentityError> {
        let real = digits.strip_prefix('3').ok_or(IdentityError)?;
        if !(6..=10).contains(&real.len()) {
            return Err(IdentityError);
        }
        positive_id(real)
    }
    /// Format a previously validated positive ID; zero produces an invalid alias.
    pub fn format(id: u32) -> String {
        format!("3{id:06}")
    }
}

fn positive_id(digits: &str) -> Result<u32, IdentityError> {
    // Both callers establish a nonempty identity before this numeric check.
    if !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return Err(IdentityError);
    }
    digits
        .parse::<u32>()
        .ok()
        .filter(|id| *id != 0)
        .ok_or(IdentityError)
}

//! Modular AllStarLink account, directory, access and reporting policy.

use super::{
    ResourceScope, jitter,
    normalize::{Fields, Layers, Rule},
};
use crate::config::{
    LinkLookupMethod,
    settings::{
        DEFAULT_ASL_INTERVAL_S, DEFAULT_ASL_REGISTRATION_URL, DEFAULT_ASL_STATUS_POST_URL,
        DEFAULT_IAX_LOCAL_PORT,
    },
};
use crate::link::{PeerIdentity, ProtocolId};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv6Addr},
    num::{NonZeroU16, NonZeroU64},
    sync::Arc,
};

const INTERVAL: Rule = Rule::Object(&[("interval_s", Rule::Unsigned(30, 600))]);

/// Default AllStarLink preferences, ordered by PCM rate and then encoded bitrate.
pub const DEFAULT_ALLSTARLINK_CODECS: [&str; 16] = [
    "opus", "slin16", "g722", "speex16", "slin", "ulaw", "alaw", "g726aal2", "adpcm", "g726",
    "ilbc", "gsm", "g729", "speex", "g723", "lpc10",
];

pub(super) const FIELDS: Fields = &[
    ("allow_nodes", Rule::Value(node_list)),
    ("deny_nodes", Rule::Value(node_list)),
    ("static_nodes", Rule::Value(normalize_static_nodes)),
    ("directory_file", Rule::Value(directory_path)),
    (
        "directory_file_contents",
        Rule::Value(|value| {
            value
                .as_str()
                .filter(|text| {
                    text.len() <= AllStarLinkProfileSettings::DIRECTORY_FILE_BYTES
                        && !text.contains('\0')
                })
                .map(Value::from)
        }),
    ),
    ("lookup_method", Rule::Choice(&["both", "dns", "file"])),
    (
        "iax",
        Rule::Object(&[
            ("codecs", Rule::Value(codec_list)),
            (
                "registration_url",
                Rule::Value(|value| endpoint(value, true)),
            ),
            ("local_port", Rule::Unsigned(1, u16::MAX as u64)),
            (
                "timing",
                Rule::Object(&[("registration_interval_s", Rule::Unsigned(30, 600))]),
            ),
        ]),
    ),
    (
        "status_post",
        Rule::Object(&[
            ("url", Rule::Value(|value| endpoint(value, false))),
            ("timing", INTERVAL),
        ]),
    ),
    ("callsign", Rule::Value(callsign)),
    ("node_number", Rule::Unsigned(1, u64::MAX)),
    ("jitter", Rule::Object(jitter::FIELDS)),
];

fn codec_list(value: &Value) -> Option<Value> {
    let entries = value.as_array()?;
    let mut seen = BTreeSet::new();
    let mut codecs = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry.as_str()?;
        let normalized = if let Some(rate) = name.strip_prefix("slin@") {
            let hz = rate.parse::<u32>().ok()?;
            if !(1..=48_000).contains(&hz) || hz.to_string() != rate {
                return None;
            }
            match hz {
                8_000 => "slin",
                16_000 => "slin16",
                _ => name,
            }
        } else if DEFAULT_ALLSTARLINK_CODECS.contains(&name) {
            name
        } else {
            return None;
        };
        if seen.insert(normalized) {
            codecs.push(Value::from(normalized));
        }
    }
    (!codecs.is_empty()).then_some(Value::Array(codecs))
}

fn node_list(value: &Value) -> Option<Value> {
    let mut seen = BTreeSet::new();
    let mut nodes = Vec::new();
    for value in value.as_array()? {
        let node = value.as_str()?;
        if node.is_empty() || node.len() > 63 || !node.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let normalized = PeerIdentity::canonical_operator(node).unwrap_or_else(|_| node.to_owned());
        if seen.insert(normalized.clone()) {
            nodes.push(Value::String(normalized));
        }
    }
    Some(Value::Array(nodes))
}

/// A configured IAX dial endpoint and its independent permitted source address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllStarLinkStaticNode {
    host: url::Host<String>,
    port: NonZeroU16,
    source: IpAddr,
    codecs: Option<Vec<String>>,
}

impl AllStarLinkStaticNode {
    /// Check the endpoint as a host without a path, credentials or port.
    pub fn new(host: &str, port: NonZeroU16, source: IpAddr) -> Option<Self> {
        let host = match host.parse::<Ipv6Addr>() {
            Ok(address) => url::Host::Ipv6(address),
            Err(_) => url::Host::parse(host).ok()?,
        };
        Some(Self {
            host,
            port,
            source: source.to_canonical(),
            codecs: None,
        })
    }

    fn from_value(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        if fields
            .keys()
            .any(|key| !matches!(key.as_str(), "host" | "port" | "source" | "codecs"))
        {
            return None;
        }
        let mut node = Self::new(
            fields.get("host")?.as_str()?,
            NonZeroU16::new(u16::try_from(fields.get("port")?.as_u64()?).ok()?)?,
            fields.get("source")?.as_str()?.parse().ok()?,
        )?;
        if let Some(configured) = fields.get("codecs") {
            node.codecs = Some(read_codec_list(&codec_list(configured)?)?);
        }
        Some(node)
    }

    /// The canonical dial host and UDP port.
    pub fn endpoint(&self) -> (&url::Host<String>, NonZeroU16) {
        (&self.host, self.port)
    }

    /// The canonical IP accepted for an incoming peer.
    pub fn source(&self) -> IpAddr {
        self.source
    }

    /// An explicit ordered replacement for this peer's site codec preferences.
    pub fn codecs(&self) -> Option<&[String]> {
        self.codecs.as_deref()
    }

    /// The public row used by both local and effective projections.
    pub fn public_value(&self) -> Value {
        let mut row = json!({"host": self.host.to_string(), "port": self.port, "source": self.source.to_string()});
        if let Some(codecs) = self.codecs() {
            row["codecs"] = json!(codecs);
        }
        row
    }
}

fn read_codec_list(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|codec| codec.as_str().map(str::to_owned))
        .collect()
}

fn normalize_static_nodes(value: &Value) -> Option<Value> {
    value
        .as_object()?
        .iter()
        .map(|(identity, row)| {
            PeerIdentity::parse(ProtocolId::AllStarLink, identity).ok()?;
            Some((
                identity.clone(),
                AllStarLinkStaticNode::from_value(row)?.public_value(),
            ))
        })
        .collect::<Option<Map<String, Value>>>()
        .map(Value::Object)
}

fn directory_path(value: &Value) -> Option<Value> {
    value
        .as_str()
        .filter(|path| !path.contains('\0'))
        .map(Value::from)
}

fn callsign(value: &Value) -> Option<Value> {
    value
        .as_str()
        .filter(|text| text.len() <= 63 && !text.chars().any(char::is_control))
        .map(Value::from)
}

fn endpoint(value: &Value, https_only: bool) -> Option<Value> {
    let raw = value.as_str()?;
    if raw.is_empty() {
        return Some(Value::from(raw));
    }
    let mut url = protocol_web_url(raw, https_only)?;
    url.set_fragment(None);
    Some(Value::from(url.as_str()))
}

/// Public AllStarLink settings independent of peer audio and other protocols.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllStarLinkProfileSettings {
    /// Explicit network node number, if configured.
    pub node_number: Option<NonZeroU64>,
    /// Optional account display callsign.
    pub callsign: String,
    /// Normalized incoming allowlist. Empty permits all verified nodes.
    pub allow_nodes: Vec<String>,
    /// Normalized incoming denylist, checked before the allowlist.
    pub deny_nodes: Vec<String>,
    /// Static rows keyed by exact AllStarLink node spelling.
    pub static_nodes: Arc<BTreeMap<String, AllStarLinkStaticNode>>,
    /// Downloaded external directory feed path. Empty leaves file lookup unavailable.
    pub directory_file: String,
    /// Authored external feed, including an explicitly empty file.
    pub directory_file_contents: Option<Arc<str>>,
    /// Source order after the separately owned static node table.
    pub lookup_method: LinkLookupMethod,
    /// Canonical HTTPS endpoint, or None when registration is disabled.
    pub registration_url: Option<String>,
    /// HTTPS registration refresh interval in seconds.
    pub registration_interval_s: u16,
    /// Local IAX listener/advertised UDP port.
    pub local_port: u16,
    /// Ordered AllStarLink codec preferences for negotiation.
    pub codecs: Vec<String>,
    /// Canonical HTTP(S) statistics endpoint, or None when reporting is disabled.
    pub status_post_url: Option<String>,
    /// Periodic status interval in seconds.
    pub status_post_interval_s: u16,
}

/// Configured ASL credential affinity. IAX uses the node even without HTTPS registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllStarLinkAccountIdentity<'a> {
    /// AllStarLink network account, independent of the local controller key.
    pub node_number: NonZeroU64,
    /// The configured registration destination, when registration is enabled.
    pub registration_url: Option<&'a str>,
}

impl AllStarLinkProfileSettings {
    /// Maximum decoded UTF-8 byte length of an account directory upload.
    pub const DIRECTORY_FILE_BYTES: usize = 512 * 1024;

    /// Inspect the checked, public identity used to match an IAX private record.
    pub fn account_identity(&self) -> Option<AllStarLinkAccountIdentity<'_>> {
        Some(AllStarLinkAccountIdentity {
            node_number: self.node_number?,
            registration_url: self.registration_url.as_deref(),
        })
    }

    pub(super) fn resolve(layers: &Layers<'_>) -> Self {
        let nodes = |field| {
            layers
                .get(field)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|node| node.as_str().expect("normalized node list").to_owned())
                .collect()
        };
        let registration_url = layers
            .text(&["iax", "registration_url"])
            .unwrap_or(DEFAULT_ASL_REGISTRATION_URL);
        let status_post_url = layers
            .text(&["status_post", "url"])
            .unwrap_or(DEFAULT_ASL_STATUS_POST_URL);
        Self {
            node_number: layers.number(&["node_number"]).and_then(NonZeroU64::new),
            callsign: layers.text(&["callsign"]).unwrap_or_default().to_owned(),
            allow_nodes: nodes(&["allow_nodes"]),
            deny_nodes: nodes(&["deny_nodes"]),
            static_nodes: Arc::new(
                layers
                    .get(&["static_nodes"])
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                    .map(|(identity, row)| {
                        (
                            identity.clone(),
                            AllStarLinkStaticNode::from_value(row).expect("normalized static node"),
                        )
                    })
                    .collect(),
            ),
            directory_file: layers
                .text(&["directory_file"])
                .unwrap_or_default()
                .to_owned(),
            directory_file_contents: layers.text(&["directory_file_contents"]).map(Arc::from),
            lookup_method: match layers.text(&["lookup_method"]) {
                Some("dns") => LinkLookupMethod::Dns,
                Some("file") => LinkLookupMethod::File,
                _ => LinkLookupMethod::default(),
            },
            registration_url: (!registration_url.is_empty()).then(|| registration_url.to_owned()),
            registration_interval_s: layers
                .number(&["iax", "timing", "registration_interval_s"])
                .map_or(DEFAULT_ASL_INTERVAL_S, |value| value as u16),
            local_port: layers
                .number(&["iax", "local_port"])
                .map_or(DEFAULT_IAX_LOCAL_PORT, |value| value as u16),
            codecs: layers
                .values(&["iax", "codecs"])
                .find(|(_, binding)| matches!(binding.scope, ResourceScope::Site(_)))
                .and_then(|(value, _)| read_codec_list(value))
                .unwrap_or_else(|| {
                    DEFAULT_ALLSTARLINK_CODECS
                        .into_iter()
                        .map(str::to_owned)
                        .collect()
                }),
            status_post_url: (!status_post_url.is_empty()).then(|| status_post_url.to_owned()),
            status_post_interval_s: layers
                .number(&["status_post", "timing", "interval_s"])
                .map_or(DEFAULT_ASL_INTERVAL_S, |value| value as u16),
        }
    }
}

fn protocol_web_url(value: &str, https_only: bool) -> Option<url::Url> {
    url::Url::parse(value).ok().filter(|url| {
        (url.scheme() == "https" || !https_only && url.scheme() == "http")
            && url.username().is_empty()
            && url.password().is_none()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_list_preserves_order_and_canonicalizes_standard_slin_rates() {
        assert_eq!(
            codec_list(&json!([
                "slin@48000",
                "slin@44100",
                "slin@8000",
                "slin@16000",
                "slin",
                "opus",
                "ulaw"
            ])),
            Some(json!([
                "slin@48000",
                "slin@44100",
                "slin",
                "slin16",
                "opus",
                "ulaw"
            ]))
        );
        assert_eq!(codec_list(&json!(["slin@1"])), Some(json!(["slin@1"])));
        for value in [
            json!([]),
            json!(["slin@0"]),
            json!(["slin@48001"]),
            json!(["slin@08"]),
            json!(["unknown"]),
        ] {
            assert_eq!(codec_list(&value), None);
        }
    }

    #[test]
    fn static_peer_codec_order_is_an_optional_complete_override() {
        let mut row = json!({"host":"192.0.2.1","port":4569,"source":"192.0.2.1"});
        let original = AllStarLinkStaticNode::from_value(&row).unwrap();
        assert!(original.codecs().is_none());
        assert_eq!(original.public_value(), row);
        row["codecs"] = json!(["slin@48000", "opus", "ulaw"]);
        let peer = AllStarLinkStaticNode::from_value(&row).unwrap();
        assert_eq!(peer.public_value(), row);
        assert_eq!(DEFAULT_ALLSTARLINK_CODECS[0], "opus");
        assert!(
            !DEFAULT_ALLSTARLINK_CODECS
                .iter()
                .any(|codec| codec.starts_with("slin@"))
        );
    }

    #[test]
    fn account_fields_ignore_invalid_urls_and_overlong_directory_contents() {
        use crate::config::resources::{
            ResourceWarning,
            candidate::{ResourceBinding, ResourceKind},
            profiles::normalize::normalize,
        };

        let id = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let binding = ResourceBinding {
            id,
            scope: ResourceScope::Port(id),
            kind: ResourceKind::Allstarlink,
        };
        let authored = json!({
            "callsign":"W1TEST",
            "directory_file_contents":"x".repeat(AllStarLinkProfileSettings::DIRECTORY_FILE_BYTES + 1),
            "iax":{"registration_url":"http://registration.example.invalid/","local_port":4569},
            "status_post":{"url":"http://status.example.invalid/update#temporary"},
        });
        let mut warnings = Vec::new();
        let result = normalize(
            binding,
            authored.as_object().unwrap(),
            FIELDS,
            &mut warnings,
        );
        assert_eq!(
            Value::Object(result),
            json!({
                "callsign":"W1TEST",
                "iax":{"local_port":4569},
                "status_post":{"url":"http://status.example.invalid/update"}
            })
        );
        for field in ["directory_file_contents", "registration_url"] {
            assert!(warnings.iter().any(
                |w| w.resource == binding && w.warning == ResourceWarning::InvalidValue(field)
            ));
        }
        for url in [
            "https://operator@status.example.invalid/",
            "https://:fixture@status.example.invalid/",
        ] {
            assert_eq!(endpoint(&json!(url), false), None);
        }
    }

    #[test]
    fn configured_node_lists_and_callsigns_reject_invalid_values() {
        for node in ["".to_owned(), "5".repeat(64), "5A5".to_owned()] {
            assert_eq!(node_list(&json!(["524950", node])), None);
        }
        assert_eq!(
            node_list(&json!(["524950", "524950", "524951"])),
            Some(json!(["524950", "524951"]))
        );
        assert_eq!(callsign(&json!("W".repeat(64))), None);
        assert_eq!(callsign(&json!("W1TEST\n")), None);
        assert_eq!(callsign(&json!("W1TEST")), Some(json!("W1TEST")));
    }
}

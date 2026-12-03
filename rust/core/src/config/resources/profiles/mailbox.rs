//! Public mailbox records and whole-identity inheritance.

use super::{
    CandidateWarning, ModularCandidate, PortKey, ResourceBinding, ResourceId, ResourceKind,
    ResourceScope,
};
use crate::config::{phone_mailboxes, resources::ResourceWarning};
use crate::link::MailboxId;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// A checked complete public identity, independently bound to its private PIN owner.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct PublicMailbox {
    /// Actual declaring resource; a local shadow gets its own identity.
    pub binding: ResourceBinding,
    /// Registered number, preserving leading zeros.
    pub number: MailboxId,
    /// Owner-provided first name.
    pub first_name: String,
    /// Owner-provided callsign.
    pub callsign: String,
    /// Stable identity of the Linux account that owns a site-wide inbox.
    pub owner_account: Option<ResourceId>,
    /// Port identities eligible for unread notices, or None for all ports.
    pub announcement_ports: Option<Vec<ResourceId>>,
}

impl PublicMailbox {
    pub(super) fn decode(
        binding: ResourceBinding,
        number: &PortKey,
        fields: &Map<String, Value>,
    ) -> Option<Self> {
        let field = |key| {
            fields
                .get(key)?
                .as_str()
                .filter(|s| phone_mailboxes::value_valid(key, s))
                .map(str::to_owned)
        };
        Some(Self {
            binding,
            number: MailboxId::new(number.as_str()).ok()?,
            first_name: field("first_name")?,
            callsign: field("callsign")?,
            owner_account: fields
                .get("owner_account")
                .and_then(Value::as_str)
                .and_then(|value| {
                    let id: ResourceId = value.parse().ok()?;
                    (id.to_string() == value).then_some(id)
                }),
            announcement_ports: fields
                .get("announcement_ports")
                .and_then(Value::as_array)
                .and_then(|ports| {
                    ports
                        .iter()
                        .map(|value| {
                            let text = value.as_str()?;
                            let id: ResourceId = text.parse().ok()?;
                            (id.to_string() == text).then_some(id)
                        })
                        .collect()
                }),
        })
    }

    /// Project the complete public fields; registry metadata stays in the envelope.
    pub fn public_fields(&self) -> Map<String, Value> {
        let mut fields = Map::from_iter([
            ("first_name".into(), Value::String(self.first_name.clone())),
            ("callsign".into(), Value::String(self.callsign.clone())),
        ]);
        if let Some(owner) = self.owner_account {
            fields.insert("owner_account".into(), Value::String(owner.to_string()));
        }
        if let Some(ports) = &self.announcement_ports {
            fields.insert(
                "announcement_ports".into(),
                Value::Array(
                    ports
                        .iter()
                        .map(|port| Value::String(port.to_string()))
                        .collect(),
                ),
            );
        }
        fields
    }
}

/// Mailbox validation failed before private graph adoption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailboxError {
    /// The requested scope is absent from the candidate.
    MissingScope,
    /// A registered identity has an invalid number or incomplete profile.
    Incomplete(ResourceBinding),
}

/// Effective mailbox identities and source-bound diagnostics for an invoking scope.
pub struct ScopedMailboxes {
    /// Site and port declarations after replacing complete same-key identities.
    pub effective: BTreeMap<PortKey, PublicMailbox>,
    /// Unknown members are ignored without exposing names or values.
    pub warnings: Vec<CandidateWarning>,
}

impl ModularCandidate<'_> {
    /// Resolve complete mailbox declarations, including the site with zero ports.
    pub fn mailbox_profiles(&self, scope: ResourceScope) -> Result<ScopedMailboxes, MailboxError> {
        let site = ResourceScope::Site(self.registry().site_id());
        let port = match scope {
            ResourceScope::Site(_) if scope == site => None,
            ResourceScope::Port(id) if self.port_metadata(id).is_some() => Some(scope),
            _ => return Err(MailboxError::MissingScope),
        };
        let mut effective = BTreeMap::<_, PublicMailbox>::new();
        let mut accounts = BTreeSet::new();
        let mut warnings = Vec::new();
        for owner in [Some(site), port].into_iter().flatten() {
            for (binding, number) in self.registry().members().iter().filter(|(binding, _)| {
                binding.scope == owner && binding.kind == ResourceKind::Mailbox
            }) {
                let fields = self
                    .member_fields(binding.id)
                    .ok_or(MailboxError::Incomplete(*binding))?;
                let mut mailbox = PublicMailbox::decode(*binding, number, fields)
                    .ok_or(MailboxError::Incomplete(*binding))?;
                warnings.extend(
                    fields
                        .keys()
                        .filter(|key| {
                            !matches!(
                                key.as_str(),
                                "first_name"
                                    | "callsign"
                                    | "pin_hash"
                                    | "owner_account"
                                    | "announcement_ports"
                            )
                        })
                        .map(|_| CandidateWarning {
                            resource: *binding,
                            warning: ResourceWarning::UnknownField,
                        }),
                );
                if fields.contains_key("owner_account")
                    && (owner != site || mailbox.owner_account.is_none())
                {
                    warnings.push(CandidateWarning {
                        resource: *binding,
                        warning: ResourceWarning::InvalidValue("owner_account"),
                    });
                    mailbox.owner_account = None;
                }
                if let Some(ports) = mailbox.announcement_ports.as_mut() {
                    let original = ports.len();
                    let mut known = BTreeSet::new();
                    ports.retain(|id| self.port_metadata(*id).is_some() && known.insert(*id));
                    if original != ports.len() {
                        warnings.push(CandidateWarning {
                            resource: *binding,
                            warning: ResourceWarning::InvalidValue("announcement_ports"),
                        });
                    }
                } else if fields.contains_key("announcement_ports") {
                    // A malformed explicit restriction must not allow every port.
                    mailbox.announcement_ports = Some(Vec::new());
                    warnings.push(CandidateWarning {
                        resource: *binding,
                        warning: ResourceWarning::InvalidValue("announcement_ports"),
                    });
                }
                // Site-owned inboxes are global and an account can have only one.
                if mailbox
                    .owner_account
                    .is_some_and(|account| !accounts.insert(account))
                    || effective
                        .get(number)
                        .is_some_and(|prior| prior.owner_account.is_some())
                {
                    warnings.push(CandidateWarning {
                        resource: *binding,
                        warning: ResourceWarning::InvalidValue("owner_account"),
                    });
                    continue;
                }
                effective.insert(number.clone(), mailbox);
            }
        }
        Ok(ScopedMailboxes {
            effective,
            warnings,
        })
    }
}

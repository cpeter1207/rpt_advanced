//! Publish an account's public mailbox association with its sealed PIN in the configuration store.
use super::super::{
    Activation, Backend, CredentialEdit, CredentialSlot, Fault, Graph, Id, Kind, Runtime, Scope,
    Snapshot, StartupStatus, Transaction, TransactionError, fresh, lock_error,
};
use rpt_advanced_core::config::resources::PortKey;
use rpt_advanced_core::link::MailboxId;
use rpt_advanced_core::management::patch::{PrivateChange, PrivateValue};
use serde_json::{Value, json};

/// A mailbox change to publish with the owning account edit.
pub(super) enum Change {
    Remove,
    Set {
        number: MailboxId,
        callsign: String,
        announcement_ports: Option<Vec<Id>>,
        pin: Option<PrivateChange>,
    },
}

impl Change {
    pub(super) fn read(
        raw: Option<Value>,
        previous: &Value,
        patch: bool,
        pin: Option<PrivateChange>,
        first_name_changed: bool,
    ) -> Result<Option<Self>, Fault> {
        let Some(raw) = raw else {
            return Ok((patch && !previous.is_null()).then_some(Self::Remove));
        };
        if raw.is_null() {
            return Ok((!previous.is_null()).then_some(Self::Remove));
        }
        let fields = raw.as_object().ok_or(Fault::Invalid)?;
        if fields.is_empty() && previous.is_null() && pin.is_none() {
            return Ok(None);
        }
        if fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "number" | "callsign" | "announcement_ports" | "pin_configured"
            )
        }) {
            return Err(Fault::Invalid);
        }
        let number = raw["number"]
            .as_str()
            .or_else(|| previous["number"].as_str())
            .and_then(|number| MailboxId::new(number).ok())
            .ok_or(Fault::Invalid)?;
        let callsign = raw["callsign"]
            .as_str()
            .or_else(|| previous["callsign"].as_str())
            .filter(|text| {
                !text.is_empty()
                    && text.len() <= 16
                    && text
                        .bytes()
                        .all(|symbol| symbol.is_ascii_alphanumeric() || b"/-".contains(&symbol))
            })
            .ok_or(Fault::Invalid)?
            .to_owned();
        let announcement_ports = raw
            .get("announcement_ports")
            .map(|value| {
                let ports = value
                    .as_array()
                    .ok_or(Fault::Invalid)?
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .and_then(super::canonical_id)
                            .ok_or(Fault::Invalid)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let unique: std::collections::BTreeSet<_> = ports.iter().copied().collect();
                if ports.len() == unique.len() {
                    Ok(ports)
                } else {
                    Err(Fault::Invalid)
                }
            })
            .transpose()?;
        if pin.is_none() && previous.is_null() {
            return Err(Fault::Invalid);
        }
        if pin.is_none()
            && !first_name_changed
            && previous["number"] == number.as_str()
            && previous["callsign"] == callsign
            && previous["announcement_ports"] == raw["announcement_ports"]
        {
            return Ok(None);
        }
        Ok(Some(Self::Set {
            number,
            callsign,
            announcement_ports,
            pin,
        }))
    }
}

fn owned_mailbox(
    snapshot: &Snapshot,
    account: Id,
) -> Option<&rpt_advanced_core::config::resources::profiles::mailbox::PublicMailbox> {
    let runtime = snapshot.views.result.as_ref().ok()?.runtime();
    runtime
        .scopes
        .get(&Scope::Site(snapshot.registry.site_id()))?
        .mailboxes
        .effective
        .values()
        .find(|row| row.owner_account == Some(account))
}

pub(super) fn first_name(snapshot: Option<&Snapshot>, account: Id) -> Option<&str> {
    owned_mailbox(snapshot?, account).map(|mailbox| mailbox.first_name.as_str())
}

pub(super) fn summary(snapshot: Option<&Snapshot>, account: Id) -> Value {
    let Some((snapshot, mailbox)) = snapshot
        .and_then(|snapshot| owned_mailbox(snapshot, account).map(|mailbox| (snapshot, mailbox)))
    else {
        return Value::Null;
    };
    let mut summary = json!({
        "number": mailbox.number.as_str(),
        "callsign": mailbox.callsign,
        "pin_configured": snapshot.configured.get(&mailbox.binding.id)
            .and_then(|flags| flags.get("pin_configured")).copied().unwrap_or(false),
    });
    if let Some(ports) = &mailbox.announcement_ports {
        summary["announcement_ports"] =
            json!(ports.iter().map(ToString::to_string).collect::<Vec<_>>());
    }
    summary
}

impl<R: Runtime> Backend<R> {
    pub(super) fn write_account_mailbox<T>(
        &self,
        account: Id,
        first_name: &str,
        expected: &str,
        change: Change,
        apply_account: impl FnOnce() -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        let progress = self.save_progress.track();
        let guard = self.store.files.try_edit().map_err(lock_error)?;
        self.admit_writer(&guard, None)?;
        let transaction = Transaction::new(&guard, self.store.limits).with_write_key(&self.key);
        let selected = transaction.inspect()?;
        let snapshot = self.snapshot(&selected, None)?;
        if snapshot.revision != expected || !self.runtime.permits_save(expected) {
            return Err(Fault::PreconditionFailed);
        }
        if selected.status == StartupStatus::SecretsUnavailable {
            return Err(Fault::Unavailable);
        }
        if selected.bookkeeping_fault || selected.status == StartupStatus::StorageFault {
            return Err(Fault::Storage);
        }
        let scope = Scope::Site(snapshot.registry.site_id());
        let prior = owned_mailbox(&snapshot, account);
        let mut graph = Graph::selected(&selected.desired);
        let mut credentials = Vec::new();
        match change {
            Change::Remove => {
                let row = prior.ok_or(Fault::PreconditionFailed)?;
                let keep = graph
                    .members(scope, Kind::Mailbox)
                    .into_iter()
                    .filter(|id| *id != row.binding.id)
                    .collect::<Vec<_>>();
                graph.set_members(scope, Kind::Mailbox, &keep)?;
            }
            Change::Set {
                number,
                callsign,
                announcement_ports,
                pin,
            } => {
                let key = PortKey::new(number.as_str().to_owned());
                let binding = if let Some(row) = prior {
                    if row.number != number {
                        graph.rename_member(row.binding, key)?;
                    }
                    row.binding
                } else {
                    graph.create(scope, Kind::Mailbox, Some(key))?
                };
                let mut fields = json!({
                    "owner_account":account.to_string(),
                    "first_name":first_name,
                    "callsign":callsign
                });
                if let Some(ports) = announcement_ports {
                    if ports
                        .iter()
                        .any(|port| !super::registered_port(Some(&snapshot), *port))
                    {
                        return Err(Fault::Invalid);
                    }
                    fields["announcement_ports"] =
                        json!(ports.iter().map(ToString::to_string).collect::<Vec<_>>());
                }
                graph.replace(binding, fields.as_object().ok_or(Fault::Invalid)?.clone())?;
                let change = if let Some(change) = pin {
                    Some(super::super::authoring::mailbox_pin(change)?)
                } else if prior.is_some_and(|row| row.number != number) {
                    // Mailbox numbers are in the sealed credential affinity. Re-key the
                    // already validated hash inside this publication when the number changes.
                    let digest = selected
                        .private
                        .credentials()
                        .map_err(|_| Fault::Unavailable)?
                        .get(binding.id, CredentialSlot::Pin)
                        .ok_or(Fault::Conflict)?;
                    let digest =
                        std::str::from_utf8(digest.expose_bytes()).map_err(|_| Fault::Storage)?;
                    Some(PrivateChange::Set(
                        PrivateValue::from_string(digest).map_err(|_| Fault::Storage)?,
                    ))
                } else {
                    None
                };
                if let Some(change) = change {
                    credentials.push(CredentialEdit {
                        resource: binding.id,
                        slot: CredentialSlot::Pin,
                        change,
                    });
                }
            }
        }
        let revision = fresh()?;
        let manifest = graph.manifest(revision)?;
        let zone = crate::schedule_zone::capture();
        let mut account_result = None;
        let mut account_error = None;
        let publication = self.publish_graph(
            (&transaction, &selected),
            (&graph, &manifest),
            &credentials,
            &progress,
            zone.as_deref(),
            || match apply_account() {
                Ok(value) => {
                    account_result = Some(value);
                    Ok(())
                }
                Err(error) => {
                    account_error = Some(error);
                    Err(TransactionError::Conflict)
                }
            },
        );
        let prepared = match publication {
            Ok(prepared) => prepared,
            Err(error) => {
                return Err(account_error.unwrap_or(if account_result.is_some() {
                    Fault::DurabilityUnknown
                } else {
                    error
                }));
            }
        };
        drop(guard);
        let revision = revision.to_string();
        let outcome = self.adopt(&revision, prepared);
        self.finish_adoption(&revision, outcome)?;
        if outcome != Activation::Confirmed {
            return Err(Fault::Conflict);
        }
        account_result.ok_or(Fault::Storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        configuration_transaction::tests::{RuntimeFixture, with_confirmed_management_store},
        management::Coordinator,
    };
    use rptadv_peer_support::sealed_records::KeyId;
    use std::sync::Arc;

    #[test]
    fn mailbox_edits_require_the_current_revision_and_available_credentials() {
        with_confirmed_management_store(|store| {
            let runtime = Arc::new(RuntimeFixture::default());
            let app = Coordinator::new(
                Arc::clone(&store),
                KeyId::new("example").unwrap(),
                "/api/v1",
                Arc::clone(&runtime),
            )
            .unwrap();
            let revision = app
                .cached
                .read()
                .unwrap()
                .as_ref()
                .unwrap()
                .revision
                .clone();
            let account = fresh().unwrap();
            let attempt = |expected| {
                app.backend.write_account_mailbox(
                    account,
                    "Operator",
                    expected,
                    Change::Remove,
                    || -> Result<(), Fault> {
                        panic!("an unadmitted edit reached the account broker")
                    },
                )
            };
            let stale = fresh().unwrap().to_string();
            assert_ne!(stale, revision);
            assert_eq!(attempt(&stale), Err(Fault::PreconditionFailed));
            runtime.set_save_inhibit(true);
            assert_eq!(attempt(&revision), Err(Fault::PreconditionFailed));
            runtime.set_save_inhibit(false);

            // This public fixture supplies no write credential.
            assert_eq!(attempt(&revision), Err(Fault::Unavailable));
            let guard = store.files.try_edit().unwrap();
            let observed = Transaction::new(&guard, store.limits).inspect().unwrap();
            assert_eq!(observed.state.desired.revision.as_str(), revision);
            assert_eq!(observed.state.activation, Activation::Confirmed);
        });
    }

    #[test]
    fn editing_a_mailbox_preserves_an_omitted_pin_and_requires_a_pin_for_creation() {
        let prior = json!({"number":"02742","callsign":"N0TEST","pin_configured":true});
        assert!(matches!(
            Change::read(None, &prior, false, None, false),
            Ok(None)
        ));
        assert!(matches!(
            Change::read(None, &prior, true, None, false),
            Ok(Some(Change::Remove))
        ));
        let moved = json!({"number":"02743","callsign":"N0TEST"});
        assert!(matches!(
            Change::read(Some(moved.clone()), &prior, false, None, false),
            Ok(Some(Change::Set { pin: None, .. }))
        ));
        assert!(matches!(
            Change::read(Some(moved), &Value::Null, false, None, false),
            Err(Fault::Invalid)
        ));
        assert!(matches!(
            Change::read(Some(prior.clone()), &prior, true, None, true),
            Ok(Some(Change::Set { number, pin: None, .. })) if number.as_str() == "02742"
        ));
    }

    #[test]
    fn pin_only_edits_require_an_existing_mailbox() {
        let existing = json!({"number":"02742", "callsign":"N0TEST", "pin_configured":true});
        let empty_edit =
            |prior: &Value, pin| Change::read(Some(json!({})), prior, false, pin, false);
        for prior in [&Value::Null, &existing] {
            assert!(matches!(empty_edit(prior, None), Ok(None)));
        }

        let pin = || {
            Some(PrivateChange::Set(
                PrivateValue::from_string("2742").unwrap(),
            ))
        };
        assert!(matches!(
            empty_edit(&Value::Null, pin()),
            Err(Fault::Invalid)
        ));
        assert!(matches!(
            empty_edit(&existing, pin()),
            Ok(Some(Change::Set { number, callsign, pin: Some(PrivateChange::Set(_)), .. }))
                if number.as_str() == "02742" && callsign == "N0TEST"
        ));
    }

    #[test]
    fn callsign_edits_validate_the_new_label_and_preserve_the_mailbox_number() {
        let prior = json!({"number":"02742", "callsign":"N0TEST", "pin_configured":true});
        let edit = |fields| Change::read(Some(fields), &prior, false, None, false);
        for fields in [
            json!({"call_sign":"K1ABC"}),
            json!({"callsign":""}),
            json!({"callsign":"AB1CDE/F-12345678"}),
            json!({"callsign":"K1 ABC"}),
        ] {
            assert!(matches!(edit(fields), Err(Fault::Invalid)));
        }
        let label = "AB1CDE/F-1234567";
        assert!(matches!(
            edit(json!({"callsign":label})),
            Ok(Some(Change::Set { number, callsign, announcement_ports: None, pin: None }))
                if number.as_str() == "02742" && callsign == label
        ));
    }
}

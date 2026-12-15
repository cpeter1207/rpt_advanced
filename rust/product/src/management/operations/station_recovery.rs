//! Fixed-purpose station recovery. The durable writer owns every accepted operation.
use super::*;
use serde::{Deserialize, Deserializer};
use tokio::sync::oneshot;

/// Only the locally authenticated recovery channel can construct these messages.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::management) enum RecoveryRequest {
    Desired {},
    Apply {
        #[serde(deserialize_with = "identity")]
        boot: Id,
        #[serde(deserialize_with = "identity")]
        request: Id,
        revision: String,
        etag: String,
    },
    Receipt {
        #[serde(deserialize_with = "identity")]
        boot: Id,
        #[serde(deserialize_with = "identity")]
        request: Id,
    },
}

fn identity<'de, D: Deserializer<'de>>(input: D) -> Result<Id, D::Error> {
    id(&Value::deserialize(input)?)
        .map_err(|_| serde::de::Error::custom("invalid operation identity"))
}

/// Keep the ledger readable by earlier installations. The station generates its
/// boot UUID after TLS provisioning and reserves this exact actor against HTTP.
pub(super) fn actor(boot: Id) -> String {
    format!("station-recovery.{boot}")
}

pub(super) fn http_actor(name: &str, boot: Id) -> Result<&str, Fault> {
    if name == actor(boot) {
        return Err(Fault::Forbidden);
    }
    Ok(name)
}

impl StationWriter {
    /// Never hold a connection permit on the store owner or cancel a dispatched apply.
    pub(crate) async fn recover(&self, body: Value) -> std::io::Result<Value> {
        let command = serde_json::from_value(body)?;
        let (reply, response) = oneshot::channel();
        let result = match self.submit(WriteRequest::StationRecovery(command, reply)) {
            Ok(()) => response.await.unwrap_or(Err(Fault::Unavailable)),
            Err(Fault::Conflict) => return Ok(json!({"error":"busy"})),
            Err(fault) => Err(fault),
        };
        Ok(result.unwrap_or_else(|fault| {
            let code = match fault {
                Fault::Gone | Fault::PreconditionFailed => "precondition",
                Fault::Missing => "missing",
                Fault::Conflict | Fault::Forbidden => "conflict",
                _ => "unavailable",
            };
            json!({"error":code})
        }))
    }
}

impl Ledger {
    pub(super) fn station_receipt(&self, boot: Id, request: Id) -> Result<Value, Fault> {
        let row = self
            .rows
            .get(&(boot, request))
            .filter(|row| {
                row.actor == actor(boot) && row.body["action"]["action"] == "apply_configuration"
            })
            .ok_or(Fault::Missing)?;
        Ok(json!({"state":row.phase.name()}))
    }
}

impl<R: Runtime> Backend<R> {
    /// Look up historical receipts independently of the currently selected revision.
    pub(in crate::management) fn station_recovery(
        &self,
        command: RecoveryRequest,
    ) -> Result<Value, Fault> {
        match command {
            RecoveryRequest::Desired {} => {
                let (snapshot, tag) = self.service_selection()?;
                Ok(
                    json!({"boot":self.boot.to_string(), "revision":snapshot.revision,
                    "etag":tag, "pending":snapshot.activation == "pending"}),
                )
            }
            RecoveryRequest::Receipt { boot, request } => {
                self.operation_snapshot()?.station_receipt(boot, request)
            }
            RecoveryRequest::Apply {
                boot,
                request,
                revision,
                etag,
            } => {
                if boot != self.boot {
                    return Err(Fault::Gone);
                }
                // This tag binds the exact revision and desired representation. The writer
                // checks it again under the edit guard before admitting any new request.
                let (snapshot, tag) = self.service_selection()?;
                if revision != snapshot.revision || etag != tag {
                    return Err(Fault::PreconditionFailed);
                }
                let receipt = self.service_operation(&actor(boot), request, json!({
                    "submitted":true, "action":{"action":"apply_configuration"}, "desired_etag":etag
                }))?;
                Ok(json!({"state":receipt["receipt"]["state"]}))
            }
        }
    }
}

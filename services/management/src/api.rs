//! HAL resources and the durable, single-writer admission ledger.
use crate::{Result, schedule};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

mod contract;
pub(crate) mod logs;
mod operations;
#[cfg(test)]
mod tests;

/// The public mount does not depend on a controller discovery response.
pub const ROOT: &str = "/api/v1/management/";
const LIMIT: usize = 256;

/// A proxy assertion is stored only until its queued request is checked again.
#[derive(Serialize, Deserialize, Clone)]
pub struct Identity {
    pub issuer: String,
    pub subject: String,
    pub principal: String,
}

/// Closed set of allowed operations. Service names are validated before dispatch.
#[derive(Serialize, Deserialize, ToSchema, Clone, PartialEq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    UpgradePackage {
        package_id: String,
        candidate_version: String,
    },
    UpgradeAllPackages {},
    RefreshPackages {},
    RollbackPackage {
        package_id: String,
        candidate_version: String,
    },
    CreateBackup {},
    RestoreBackup {
        backup_id: Uuid,
        destination_id: Uuid,
    },
    ConfigureClock {
        timezone: String,
        pool: String,
        ntp: bool,
        local_time: Option<String>,
    },
    Service {
        unit: String,
        operation: String,
    },
    RestartController {},
    RebootHost {},
}

/// The configuration editor and scheduler use private admission paths.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum Task {
    Manual(Action),
    Switch(Value),
    Scheduled,
}

/// Version-one socket messages. The worker checks fields after peer identity.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "op", rename_all = "snake_case")]
pub enum Call {
    Run { id: Uuid, task: Task },
    Receipt { id: Uuid },
    Destination,
    Packages,
    Clock,
    Services,
    Network { request: Value },
    Logs { path: String },
    Backups,
}

/// Production calls the protected broker and worker sockets.
pub trait Services {
    fn authorize(&self, identity: &Identity) -> Result<Uuid>;
    fn query(&self, call: Call) -> Result<Value>;
}

/// Decoded request after transport and size validation.
pub struct Request {
    pub method: String,
    pub path: String,
    pub body: Value,
    pub etag: Option<String>,
    pub create: bool,
}
impl Request {
    /// Read one origin-relative resource below the service mount.
    pub fn get(path: &str) -> Self {
        Self {
            method: "GET".into(),
            path: path.into(),
            body: Value::Null,
            etag: None,
            create: false,
        }
    }
    fn edit(&self, current: &Reply) -> Result<Value> {
        match self.etag.as_deref() {
            None => Err("precondition_required"),
            Some(tag) if tag != current.etag() => Err("stale"),
            _ => self.project(&current.body["configuration"]),
        }
    }
    fn project(&self, old: &Value) -> Result<Value> {
        let mut view = json!({"configuration":old});
        match self.method.as_str() {
            "PUT" => view = self.body.clone(),
            "PATCH" => {
                let patch: json_patch::Patch =
                    serde_json::from_value(self.body.clone()).map_err(|_| "invalid")?;
                if patch.len() > 64 {
                    return Err("invalid");
                }
                // Copy can exponentially amplify a small patch. Limit every intermediate.
                for op in patch.0 {
                    json_patch::patch(&mut view, &[op]).map_err(|_| "invalid")?;
                    if view.to_string().len() > 65536 {
                        return Err("invalid");
                    }
                }
            }
            _ => return Err("method"),
        }
        if view.as_object().map(|v| v.len()) != Some(1) {
            return Err("invalid");
        }
        view.get("configuration").cloned().ok_or("invalid")
    }
}

/// A HAL document, generated OpenAPI, or structured failure.
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

fn digest(value: &Value) -> String {
    let hash = ring::digest::digest(&ring::digest::SHA256, value.to_string().as_bytes());
    hash.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}
impl Reply {
    /// Include the entire representation in the strong validator.
    pub fn etag(&self) -> String {
        format!("\"{}\"", digest(&self.body))
    }
    fn hal(path: &str, mut body: Value) -> Self {
        let links = &mut body["_links"];
        links["self"] = json!({"href":format!("{ROOT}{path}")});
        links["up"] = json!({"href":ROOT});
        links["describedby"] = json!({"href":format!("{ROOT}openapi.json")});
        Self { status: 200, body }
    }
    /// Keep all transport and service errors independent of submitted data.
    pub fn error(code: &str) -> Self {
        let status = match code {
            "forbidden" => 403,
            "missing" => 404,
            "method" => 405,
            "expired" => 410,
            "stale" => 412,
            "precondition_required" => 428,
            "busy" | "frozen" => 409,
            "invalid"
            | "invalid_clock"
            | "invalid_schedule"
            | "invalid_destination"
            | "invalid_package" => 422,
            "media" => 415,
            "bad_request" => 400,
            "too_large" => 413,
            _ => 503,
        };
        Self {
            status,
            body: json!({"error":{"code":code,"status":status}}),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, ToSchema)]
#[serde(deny_unknown_fields)]
struct Policy {
    enabled: bool,
    at: String,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    boot: Uuid,
    request: Uuid,
    id: Uuid,
    actor: Uuid,
    identity: Option<Identity>,
    configuration: Value,
    task: Option<Task>,
    receipt: Value,
    submitted_from: Option<(String, Value)>,
}
impl Entry {
    fn path(&self) -> String {
        format!("operations/{}/{}/", self.boot, self.request)
    }
    fn link(&self) -> Value {
        json!({"href":format!("{ROOT}{}",self.path())})
    }
    fn reply(&self) -> Reply {
        Reply::hal(
            &self.path(),
            json!({"configuration":self.configuration,"receipt":self.receipt}),
        )
    }
    fn active(&self) -> bool {
        matches!(self.receipt["state"].as_str(), Some("queued" | "running"))
    }
}

/// One transaction owns schedules, occurrence claims, switches and receipts.
#[derive(Serialize, Deserialize)]
pub struct Ledger {
    boot: Uuid,
    policy: Policy,
    generation: Uuid,
    claim: Option<(Uuid, i64)>,
    #[serde(default)]
    last_package_refresh: i64,
    entries: Vec<Entry>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self::new()
    }
}
impl Ledger {
    /// An unprovisioned appliance never creates backups on a schedule.
    pub fn new() -> Self {
        Self {
            boot: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            last_package_refresh: 0,
            entries: vec![],
            claim: None,
            policy: Policy {
                enabled: false,
                at: String::new(),
            },
        }
    }
    /// Expire drafts from a previous daemon invocation, preserving submitted work.
    pub fn rotate(&mut self) {
        self.boot = Uuid::new_v4();
        self.entries.retain(|e| e.task.is_some());
        // Protect in-flight work even when loading a ledger with older ordering.
        self.entries.sort_by_key(Entry::active);
        let n = self.entries.len().saturating_sub(LIMIT);
        self.entries.drain(..n);
    }
    /// Authenticate every route, including discovery and contract reads.
    pub fn handle(
        &mut self,
        host: &impl Services,
        identity: &Identity,
        req: &Request,
        now: i64,
    ) -> Result<Reply> {
        let actor = host.authorize(identity)?;
        let (path, query) = req.path.split_once('?').unwrap_or((&req.path, ""));
        let route = contract::route(path, &req.method)?;
        if !query.is_empty() && !matches!(path, "packages/" | "logs/" | "network/") {
            return Err("invalid");
        }
        let response = match route {
            "" => Reply::hal("", contract::root()),
            "health/" => Reply::hal(
                path,
                json!({"status":{"ready":true,"accounts":true,"worker":host.query(Call::Destination).is_ok()}}),
            ),
            "openapi.json" => Reply {
                status: 200,
                body: contract::schema(),
            },
            "operations/" => {
                let links: Vec<_> = self.entries.iter().rev().map(Entry::link).collect();
                Reply::hal(
                    path,
                    json!({"boot_id":self.boot,"_links":{"item":links,
                    "rpt:request":{"href":format!("{ROOT}operations/{}/{{request}}/",self.boot),"templated":true}}}),
                )
            }
            "operations/{boot_id}/{request_id}/" => self.operation(req, identity, actor)?,
            "backup-schedule/" => self.edit_schedule(req, now)?,
            "clock/" => Reply::hal(path, json!({"status":host.query(Call::Clock)?})),
            "services/" => Reply::hal(path, host.query(Call::Services)?),
            "network/" => {
                let request = match (req.method.as_str(), query) {
                    ("GET", "") => Value::Null,
                    ("GET", "scan=true") => json!({"action":"scan"}),
                    ("PUT", "") => {
                        let current = host.query(Call::Network {
                            request: Value::Null,
                        })?;
                        let change = req.edit(&Reply::hal(path, current))?;
                        if !matches!(
                            change["action"].as_str(),
                            Some("configure" | "connect" | "join" | "forget")
                        ) {
                            return Err("invalid");
                        }
                        change
                    }
                    _ => return Err("invalid"),
                };
                Reply::hal(path, host.query(Call::Network { request })?)
            }
            "backup-destination/" => {
                self.destination(req, identity, actor, host.query(Call::Destination)?)?
            }
            "logs/" => Reply::hal(
                path,
                host.query(Call::Logs {
                    path: logs::path(query)?,
                })?,
            ),
            "packages/" | "packages/{package_id}/" => {
                contract::collection(&req.path, host.query(Call::Packages)?, true)?
            }
            _ => contract::collection(path, host.query(Call::Backups)?, false)?,
        };
        Ok(response)
    }
}

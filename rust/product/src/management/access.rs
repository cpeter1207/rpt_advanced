//! Linux account administration and separately owned opaque REST credentials.
mod mailbox;
use super::stage::Mode;
use super::{AdmittedRequest, Api, Fault, Id, ManagedStore, Route, Target, fresh, hex, response};
use rpt_advanced_core::management::{
    patch::{self, PatchPolicy, PrivateChange},
    routes::{Parameters, linux_username},
};
use rptadv_peer_support::{
    https::{BrowserPrincipal, Method, Response, ServiceId, StatusCode},
    working_files::{
        EditGuard,
        immutable::{InstallError, artifact_sha256},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::{Component, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use zeroize::Zeroizing;

const USER_ROOT: &str = "/access/users/";
const KEY_ROOT: &str = "/access/api-keys/";
const LIMIT: u64 = 1024 * 1024;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccessProvisioning {
    account_socket: PathBuf,
    issuer: String,
}

impl AccessProvisioning {
    pub(crate) fn valid(&self) -> bool {
        self.account_socket.is_absolute()
            && !self
                .account_socket
                .components()
                .any(|part| part == Component::ParentDir)
            && url::Url::parse(&self.issuer).is_ok_and(|url| {
                // The URL parser requires a host for HTTPS.
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
    }
}

pub(crate) struct Access {
    config: AccessProvisioning,
    keys: Mutex<Option<KeyRoster>>,
    revision: Arc<AtomicU64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Key {
    name: String,
    digest: String,
}

#[derive(Default)]
struct KeyRoster {
    items: BTreeMap<String, Key>,
    fingerprint: Option<[u8; 32]>,
}

impl KeyRoster {
    fn read(guard: &EditGuard<'_>) -> Result<Self, Fault> {
        Self::decode(guard.read_access_keys(LIMIT).map_err(|_| Fault::Storage)?)
    }

    fn decode(bytes: Option<Vec<u8>>) -> Result<Self, Fault> {
        let Some(bytes) = bytes else {
            return Ok(Self::default());
        };
        let value = rptadv_json::decode_value(&bytes).map_err(|_| Fault::Storage)?;
        let items =
            serde_json::from_value::<BTreeMap<String, Key>>(value).map_err(|_| Fault::Storage)?;
        if items.iter().any(|(id, key)| {
            canonical_id(id).is_none()
                || key_name(&key.name).is_none()
                || key.digest.len() != 64
                || !key.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            return Err(Fault::Storage);
        }
        Ok(Self {
            items,
            fingerprint: Some(artifact_sha256(&bytes)),
        })
    }

    fn verify(&self, token: &str) -> Option<&str> {
        let (id, tail) = token.strip_prefix("rptadv_")?.split_once('_')?;
        let (first, second) = tail.split_once('_')?;
        canonical_id(id)?;
        canonical_id(first)?;
        canonical_id(second)?;
        let (key_id, key) = self.items.get_key_value(id)?;
        let wanted = hex(&artifact_sha256(token.as_bytes()));
        // Compare the digests without stopping at the first differing byte.
        let difference = key
            .digest
            .bytes()
            .zip(wanted.bytes())
            .fold(0, |difference, (left, right)| difference | (left ^ right));
        (difference == 0).then_some(key_id.as_str())
    }

    fn issue(&mut self, name: String) -> Result<(String, Zeroizing<String>), Fault> {
        let id = fresh()?.to_string();
        let token = Zeroizing::new(format!("rptadv_{id}_{}_{}", fresh()?, fresh()?));
        let digest = hex(&artifact_sha256(token.as_bytes()));
        self.items.insert(id.clone(), Key { name, digest });
        Ok((id, token))
    }
}

fn canonical_id(text: &str) -> Option<Id> {
    let parsed: Id = text.parse().ok()?;
    (parsed.to_string() == text).then_some(parsed)
}

fn account_id<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Id, D::Error> {
    let text = String::deserialize(input)?;
    canonical_id(&text).ok_or_else(|| serde::de::Error::custom("invalid account identity"))
}

fn registered_port(snapshot: Option<&super::Snapshot>, port: Id) -> bool {
    snapshot.is_some_and(|snapshot| {
        snapshot
            .registry
            .binding(super::Scope::Port(port), super::Kind::Metadata)
            .is_some()
    })
}

fn key_name(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty() && trimmed.chars().count() <= 80 && !trimmed.chars().any(char::is_control))
        .then(|| trimmed.to_owned())
}

fn password(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= 512 && !text.contains(['\0', '\n', '\r']))
}

fn public_key(api: &Api, id: &str, key: &Key) -> Value {
    let mut links = api.links(&format!("{KEY_ROOT}{id}/"), "api-key");
    links["up"] = api.href(KEY_ROOT);
    json!({"name":key.name,"_links":links})
}

fn collection(api: &Api, path: &str, profile: &str, items: Vec<Value>) -> Value {
    let mut links = api.links(path, profile);
    links["up"] = api.href("/");
    links["item"] = Value::Array(
        items
            .iter()
            .map(|item| item["_links"]["self"].clone())
            .collect(),
    );
    json!({"_embedded":{"items":items},"_links":links})
}

fn success(body: Value, route: &Route, created: bool) -> Response<Vec<u8>> {
    let location = body["_links"]["self"]["href"].as_str().map(str::to_owned);
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let mut reply = response(status, body, Some(route), "application/hal+json");
    if let (true, Some(location)) = (created, location) {
        reply
            .headers_mut()
            .insert("location", location.parse().expect("built member URL"));
    }
    reply
}

fn no_content() -> Response<Vec<u8>> {
    let mut reply = Response::new(Vec::new());
    *reply.status_mut() = StatusCode::NO_CONTENT;
    reply
        .headers_mut()
        .insert("cache-control", "no-store".parse().expect("cache policy"));
    reply
}

/// A controller capability assigned by an access role.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Permission {
    Ssh,
    Sudo,
    WebConsole,
    AccountAdministration,
    AccountLifecycle,
    SystemAdministration,
    SiteAdministration,
    PortManagement,
    PortConfiguration,
    LinkControl,
    RadioListen,
    RadioPtt,
    RadioDtmf,
    VoiceMessaging,
    AnnouncementManagement,
}

#[derive(Clone, Deserialize, Serialize)]
struct Grant {
    permission: Permission,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<String>,
}

/// Grants resolved against a currently valid, stable Linux account.
#[derive(Clone, Deserialize)]
pub(crate) struct AccountAuthority {
    #[serde(rename = "account_id", deserialize_with = "account_id")]
    pub(crate) id: Id,
    username: String,
    managed: bool,
    enabled: bool,
    effective_grants: Vec<Grant>,
}

impl AccountAuthority {
    /// Whether the Linux account is currently enabled.
    pub(crate) fn active(&self) -> bool {
        self.enabled
    }

    /// A site grant covers every port. A port grant covers exactly that port.
    pub(crate) fn permits(&self, permission: Permission, port: Option<Id>) -> bool {
        self.active()
            && self.effective_grants.iter().any(|grant| {
                grant.permission == permission
                    && grant
                        .port
                        .as_deref()
                        .is_none_or(|id| canonical_id(id) == port && port.is_some())
            })
    }

    fn can_issue_api_keys(&self) -> bool {
        [
            Permission::AccountAdministration,
            Permission::SiteAdministration,
            Permission::PortManagement,
            Permission::PortConfiguration,
            Permission::LinkControl,
            Permission::AnnouncementManagement,
            Permission::RadioDtmf,
        ]
        .into_iter()
        .all(|permission| self.permits(permission, None))
    }

    pub(super) fn can_commission(&self) -> bool {
        [
            Permission::PortManagement,
            Permission::PortConfiguration,
            Permission::RadioListen,
            Permission::RadioPtt,
        ]
        .into_iter()
        .all(|permission| self.permits(permission, None))
    }

    pub(super) fn capabilities(&self) -> Value {
        json!({
            "account_lifecycle": self.permits(Permission::AccountLifecycle, None),
            "port_management": self.permits(Permission::PortManagement, None),
            "system_administration": self.permits(Permission::SystemAdministration, None),
            "issue_api_keys": self.can_issue_api_keys()
        })
    }
}

// The browser identity is independently resolved from the proxy's assertion.
const ACCOUNT_ACTOR_PREFIX: &str = "linux-account-";

pub(super) fn browser_actor(authority: &AccountAuthority) -> Result<ServiceId, Fault> {
    ServiceId::new(&format!("{ACCOUNT_ACTOR_PREFIX}{}", authority.id)).map_err(|_| Fault::Storage)
}

pub(super) fn actor_account(actor: &str) -> Option<Id> {
    canonical_id(actor.strip_prefix(ACCOUNT_ACTOR_PREFIX)?)
}

pub(super) fn route_authority(
    authority: &AccountAuthority,
    target: Target,
    params: Parameters<'_>,
    method: &Method,
) -> Result<(), Fault> {
    use rpt_advanced_core::config::resources::candidate::ResourceKind as Kind;
    let permission = match target {
        target if target.is_commissioning() => {
            return authority
                .can_commission()
                .then_some(())
                .ok_or(Fault::Forbidden);
        }
        Target::Collection(Kind::Mailbox)
        | Target::Member(Kind::Mailbox)
        | Target::Credentials(Kind::Mailbox) => {
            if *method != Method::GET && authority.managed {
                return Err(Fault::Forbidden);
            }
            Permission::AccountAdministration
        }
        Target::AccessUsers if *method == Method::POST => Permission::AccountLifecycle,
        Target::AccessUser if *method == Method::DELETE => Permission::AccountLifecycle,
        Target::ApiKeys if *method == Method::POST => {
            return authority
                .can_issue_api_keys()
                .then_some(())
                .ok_or(Fault::Forbidden);
        }
        target if target.is_access() => Permission::AccountAdministration,
        target if target.is_webrtc() => Permission::RadioListen,
        Target::Operation => return Ok(()), // Check the assembled action and targets.
        _ if *method == Method::GET || target.is_voice() => return Ok(()),
        target
            if matches!(
                target,
                Target::Collection(Kind::Metadata) | Target::Metadata
            ) && (*method == Method::POST
                || *method == Method::DELETE && params.port.is_some()) =>
        {
            return authority
                .permits(Permission::PortManagement, None)
                .then_some(())
                .ok_or(Fault::Forbidden);
        }
        Target::Collection(Kind::Announcement) | Target::Member(Kind::Announcement) => {
            Permission::AnnouncementManagement
        }
        _ if params.port.is_some() => Permission::PortConfiguration,
        _ => Permission::SiteAdministration,
    };
    if authority.permits(permission, params.port) {
        Ok(())
    } else {
        Err(Fault::Forbidden)
    }
}

/// Classify each decoded action, including children of a browser's DTMF invocation.
fn browser_dtmf_action_allowed(
    action: &rpt_advanced_core::command_language::Action,
    link: bool,
    configuration: bool,
    site: bool,
    announcements: bool,
) -> bool {
    use rpt_advanced_core::{
        command::LinkAction as L,
        command_language::{Action as A, HostAction, RadioAction},
        config::resources::candidate::ResourceKind,
    };
    match action {
        A::Link(command) => match command.action {
            L::Status
            | L::LastKeyed
            | L::FullStatus
            | L::Time
            | L::SiteStatus
            | L::Message
            | L::CancelMessage => true,
            L::Disconnect
            | L::Monitor
            | L::Transceive
            | L::Command
            | L::DisconnectAll
            | L::DisconnectPermanentAll
            | L::LocalMonitor
            | L::DisconnectPermanent
            | L::PermanentMonitor
            | L::PermanentTransceive
            | L::ReconnectAll
            | L::ReconnectPermanentAll
            | L::PermanentLocalMonitor
            | L::DisconnectNonPermanentAll
            | L::EchoTelemetry => link,
            L::ParrotEnable | L::ParrotDisable => configuration,
            L::AdminUnlock | L::AdminLock | L::PadTest | L::RemoteBase => false,
        },
        A::PhoneDial(_)
        | A::PhoneHangup(_)
        | A::ScopedLinks(..)
        | A::Mute(_)
        | A::ExitCommandMode
        | A::SendCommandDigit(..) => link,
        A::Radio(RadioAction::Command(command)) => !command.administrative() || configuration,
        A::Radio(_) | A::Message(..) => configuration,
        A::SetTelemetryEnabled {
            kind: ResourceKind::Announcement,
            ..
        } => announcements,
        A::SetTelemetryEnabled { .. } => configuration,
        A::Site(_) => site,
        A::CallMacro(_) | A::ExecuteDtmf(_) | A::Pause(_) | A::Host(HostAction::LinkStatus) => true,
        _ => false,
    }
}

pub(super) fn operation_authority(authority: &AccountAuthority, body: &Value) -> Result<(), Fault> {
    if !authority.permits(Permission::WebConsole, None) {
        return Err(Fault::Forbidden);
    }
    let action = body["action"]["action"].as_str().ok_or(Fault::Invalid)?;
    let permission = match action {
        "connect"
        | "connect_permanent"
        | "disconnect"
        | "disconnect_permanent"
        | "disconnect_all"
        | "disconnect_nonpermanent_all"
        | "pause_permanent_links"
        | "resume_permanent_links"
        | "reconnect_all"
        | "phone_dial"
        | "phone_hangup"
        | "select_command_target"
        | "rx_mute_toggle"
        | "link_status"
        | "last_keyed"
        | "network_status" => Permission::LinkControl,
        "execute_dtmf" => Permission::RadioDtmf,
        "apply_configuration"
        | "reload_configuration"
        | "restart_controller"
        | "reboot_system"
        | "run_macro"
        | "macro" => Permission::SiteAdministration,
        _ => Permission::PortConfiguration,
    };
    // Site operations and arbitrary macros can affect more than their selected port.
    if permission == Permission::SiteAdministration {
        return authority
            .permits(permission, None)
            .then_some(())
            .ok_or(Fault::Forbidden);
    }
    let targets = body["targets"].as_array().ok_or(Fault::Invalid)?;
    if targets.iter().all(|target| {
        target
            .as_str()
            .and_then(canonical_id)
            .is_some_and(|port| authority.permits(permission, Some(port)))
    }) {
        Ok(())
    } else {
        Err(Fault::Forbidden)
    }
}

#[derive(Deserialize)]
struct User {
    #[serde(flatten)]
    authority: AccountAuthority,
    first_name: Option<String>,
    roles: Vec<String>,
    role_groups: Vec<String>,
    revision: String,
}

impl User {
    fn authoring(&self, snapshot: Option<&super::Snapshot>) -> Value {
        let first_name = self
            .first_name
            .as_deref()
            .or_else(|| mailbox::first_name(snapshot, self.authority.id))
            .unwrap_or_default();
        json!({
            "first_name": first_name,
            "roles": self.roles,
            "role_groups": self.role_groups,
            "enabled": self.authority.enabled
        })
    }

    fn public(&self, api: &Api, snapshot: Option<&super::Snapshot>) -> Result<Value, Fault> {
        let name = &self.authority.username;
        if !linux_username(name) {
            return Err(Fault::Unavailable);
        }
        let mut links = api.links(&format!("{USER_ROOT}{name}/"), "access-user");
        links["up"] = api.href(USER_ROOT);
        let mut user = self.authoring(snapshot);
        user["username"] = json!(name);
        user["mailbox"] = mailbox::summary(snapshot, self.authority.id);
        user["managed"] = json!(self.authority.managed);
        user["account_id"] = json!(self.authority.id.to_string());
        user["password_configured"] = json!(true);
        user["_links"] = links;
        Ok(user)
    }
}

fn edit(
    request: &AdmittedRequest,
    prior: &Value,
    writable: &[&str],
    secret_slots: &[&str],
) -> Result<patch::StagedPatch, Fault> {
    let policy = PatchPolicy {
        writable,
        server_owned: &[
            "/_links",
            "/id",
            "/account_id",
            "/managed",
            "/password_configured",
            "/mailbox/pin_configured",
        ],
        secret_slots,
    };
    if request.method == Method::PATCH {
        Mode::Patch(prior)
    } else {
        Mode::Replace
    }
    .stage(&policy, request.body.as_bytes(), Fault::Invalid)
}

fn member_validator(api: &Api, value: &Value, revision: &str) -> Result<String, Fault> {
    let path = value["_links"]["self"]["href"]
        .as_str()
        .and_then(|href| href.strip_prefix(&api.mount))
        .ok_or(Fault::Storage)?;
    Ok(super::validator(path, revision, value))
}

fn with_member_validator(api: &Api, mut value: Value, revision: &str) -> Result<Value, Fault> {
    value["etag"] = json!(member_validator(api, &value, revision)?);
    Ok(value)
}

fn member_response(
    api: &Api,
    request: &AdmittedRequest,
    mut value: Value,
    revision: &str,
    route: &Route,
) -> Result<Response<Vec<u8>>, Fault> {
    let tag = member_validator(api, &value, revision)?;
    let etag = tag.parse().expect("quoted hexadecimal member validator");
    value["etag"] = json!(tag);
    let mut reply = success(value, route, request.method == Method::POST);
    reply.headers_mut().insert("etag", etag);
    Ok(reply)
}

fn require_member(
    api: &Api,
    request: &AdmittedRequest,
    value: &Value,
    revision: &str,
) -> Result<(), Fault> {
    super::require(&request.headers, &member_validator(api, value, revision)?)
}

impl Access {
    pub(crate) fn new(config: AccessProvisioning) -> Self {
        Self {
            config,
            keys: Mutex::new(None),
            revision: Arc::new(AtomicU64::new(1)),
        }
    }

    pub(crate) fn browser_authority(
        &self,
        principal: &BrowserPrincipal,
    ) -> Result<AccountAuthority, Fault> {
        if principal.issuer() != self.config.issuer {
            return Err(Fault::Forbidden);
        }
        let asserted = principal.username().ok_or(Fault::Forbidden)?;
        let (username, identity) = asserted
            .split_once('+')
            .map_or((asserted, None), |(name, id)| (name, canonical_id(id)));
        if !linux_username(username) || (asserted != username && identity.is_none()) {
            return Err(Fault::Forbidden);
        }
        let authority: AccountAuthority = serde_json::from_value(
            self.accounts(&json!({"op":"get","username":username}))
                .map_err(|fault| {
                    if fault == Fault::Missing {
                        Fault::Forbidden
                    } else {
                        fault
                    }
                })?,
        )
        .map_err(|_| Fault::Unavailable)?;
        if !authority.permits(Permission::WebConsole, None)
            || (identity != Some(authority.id) && (identity.is_some() || authority.managed))
        {
            return Err(Fault::Forbidden);
        }
        Ok(authority)
    }

    fn listed_accounts<T: serde::de::DeserializeOwned>(&self) -> Result<Vec<T>, Fault> {
        serde_json::from_value(self.accounts(&json!({"op":"list"}))?)
            .map_err(|_| Fault::Unavailable)
    }

    /// The broker validates current Linux bindings for every listed account.
    /// GET status requires the same global console grant as browser admission.
    pub(super) fn status_readers(&self) -> Result<BTreeSet<Id>, Fault> {
        Ok(self
            .listed_accounts::<AccountAuthority>()?
            .into_iter()
            .filter(|account| account.permits(Permission::WebConsole, None))
            .map(|account| account.id)
            .collect())
    }

    /// Revision of controller-managed grants, used to revoke existing sessions.
    pub(crate) fn authority_revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(super) fn command_authorization(
        &self,
        authority: &AccountAuthority,
        revision: u64,
        port: Id,
    ) -> Arc<rpt_advanced_core::command_language::CommandAuthorization> {
        let link = authority.permits(Permission::LinkControl, Some(port));
        let configuration = authority.permits(Permission::PortConfiguration, Some(port));
        let site = authority.permits(Permission::SiteAdministration, None);
        let announcements = authority.permits(Permission::AnnouncementManagement, Some(port));
        Arc::new(
            rpt_advanced_core::command_language::CommandAuthorization::new(
                Arc::clone(&self.revision),
                revision,
                move |action| {
                    browser_dtmf_action_allowed(action, link, configuration, site, announcements)
                },
            ),
        )
    }

    /// Resolve the signed-in account before a private voice session.
    pub(crate) fn voice_user(
        &self,
        principal: &BrowserPrincipal,
    ) -> Result<AccountAuthority, Fault> {
        self.browser_authority(principal)
    }

    /// Resolve a current account identity from an authenticated mailbox owner.
    pub(crate) fn account_authority(&self, id: Id) -> Result<AccountAuthority, Fault> {
        serde_json::from_value(self.accounts(&json!({"op":"authority","id":id.to_string()}))?)
            .map_err(|_| Fault::Unavailable)
    }

    pub(super) fn machine(&self, store: &ManagedStore, token: &str) -> Result<ServiceId, Fault> {
        self.with_keys(store, |roster| {
            let id = roster.verify(token).ok_or(Fault::Unauthorized)?;
            ServiceId::new(&format!("api-key-{id}")).map_err(|_| Fault::Storage)
        })
    }

    fn with_keys<T>(
        &self,
        store: &ManagedStore,
        use_keys: impl FnOnce(&KeyRoster) -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        let mut keys = self.keys.lock().map_err(|_| Fault::Storage)?;
        let roster = match &mut *keys {
            Some(roster) => roster,
            empty @ None => {
                let edit = store.files.try_edit().map_err(|_| Fault::Unavailable)?;
                empty.insert(KeyRoster::read(&edit)?)
            }
        };
        use_keys(roster)
    }

    fn change_keys<T>(
        &self,
        store: &ManagedStore,
        change: impl FnOnce(&mut KeyRoster) -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        let mut cached = self.keys.lock().map_err(|_| Fault::Storage)?;
        let edit = store.files.try_edit().map_err(|_| Fault::Unavailable)?;
        store.check_writer(&edit, None)?;
        let mut roster = KeyRoster::read(&edit)?;
        let result = change(&mut roster)?;
        let bytes = serde_json::to_vec(&roster.items).map_err(|_| Fault::Storage)?;
        if let Err(error) = edit.replace_access_keys(roster.fingerprint.as_ref(), &bytes, LIMIT) {
            *cached = None;
            return Err(if matches!(error, InstallError::DurabilityUnknown) {
                Fault::DurabilityUnknown
            } else {
                Fault::Storage
            });
        }
        roster.fingerprint = Some(artifact_sha256(&bytes));
        *cached = Some(roster);
        Ok(result)
    }

    fn accounts(&self, operation: &Value) -> Result<Value, Fault> {
        let mut socket =
            UnixStream::connect(&self.config.account_socket).map_err(|_| Fault::Unavailable)?;
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .map_err(|_| Fault::Unavailable)?;
        socket
            .set_write_timeout(Some(Duration::from_secs(3)))
            .map_err(|_| Fault::Unavailable)?;
        let bytes = Zeroizing::new(serde_json::to_vec(operation).map_err(|_| Fault::Invalid)?);
        let changes_authority = operation["validate_only"] != Value::Bool(true)
            && matches!(
                operation["op"].as_str(),
                Some(
                    "user-create"
                        | "user-edit"
                        | "user-delete"
                        | "policy-create"
                        | "policy-edit"
                        | "policy-delete"
                )
            );
        let exchange = || {
            socket.write_all(&bytes).map_err(|_| Fault::Unavailable)?;
            socket
                .shutdown(Shutdown::Write)
                .map_err(|_| Fault::Unavailable)?;
            let mut reply = Vec::new();
            socket
                .take(LIMIT + 1)
                .read_to_end(&mut reply)
                .map_err(|_| Fault::Unavailable)?;
            if reply.len() as u64 > LIMIT {
                return Err(Fault::Unavailable);
            }
            rptadv_json::decode_value(&reply).map_err(|_| Fault::Unavailable)
        };
        let reply = exchange();
        // A lost reply after the request was sent does not establish a rollback.
        // Revalidate live authority against the broker before continuing to use it.
        let error = reply
            .as_ref()
            .ok()
            .and_then(|value| value.get("error"))
            .and_then(Value::as_str);
        if changes_authority && error.is_none_or(|error| error == "unavailable") {
            self.revision.fetch_add(1, Ordering::Release);
        }
        match error {
            Some("missing") => Err(Fault::Missing),
            Some("protected") => Err(Fault::Forbidden),
            Some("exists") => Err(Fault::AccountExists),
            Some("last_account") => Err(Fault::LastAccount),
            Some("referenced") => Err(Fault::Conflict),
            Some("stale") => Err(Fault::PreconditionFailed),
            Some("invalid") => Err(Fault::Invalid),
            Some(_) => Err(Fault::Unavailable),
            None => reply?.get("result").cloned().ok_or(Fault::Unavailable),
        }
    }

    /// Handle an access request after the coordinator selects a supported method.
    pub(super) fn request<R: super::Runtime>(
        &self,
        api: &Api,
        backend: &super::Backend<R>,
        request: &AdmittedRequest,
        route: &Route,
        params: Parameters<'_>,
    ) -> Result<Response<Vec<u8>>, Fault> {
        if request.target.query().is_some() {
            return Err(Fault::Malformed);
        }
        let actor = request
            .browser_principal()
            .map(|principal| {
                let authority = self.browser_authority(principal)?;
                route_authority(&authority, route.target, params, &request.method)?;
                Ok::<_, Fault>(authority.id)
            })
            .transpose()?;
        match route.target {
            Target::AccessUsers | Target::AccessUser => {
                self.users(api, backend, request, route, params.name, actor)
            }
            Target::AccessRoles
            | Target::AccessRole
            | Target::AccessRoleGroups
            | Target::AccessRoleGroup => {
                self.policy(api, backend, request, route, params.request, actor)
            }
            Target::ApiKeys | Target::ApiKey => {
                self.keys(api, &backend.store, request, route, params.request)
            }
            _ => Err(Fault::Missing),
        }
    }

    fn users<R: super::Runtime>(
        &self,
        api: &Api,
        backend: &super::Backend<R>,
        request: &AdmittedRequest,
        route: &Route,
        username: Option<&str>,
        actor: Option<Id>,
    ) -> Result<Response<Vec<u8>>, Fault> {
        let captured = backend.cached.read().map_err(|_| Fault::Storage)?.clone();
        let snapshot = captured.as_deref();
        let saved = snapshot.map(|snapshot| snapshot.revision.as_str());
        let version = |user: &User| format!("{}:{}", user.revision, saved.unwrap_or_default());
        let public = |user: &User| user.public(api, snapshot);
        if request.method == Method::GET && username.is_none() {
            let rows = self.listed_accounts::<User>()?;
            let items = rows
                .iter()
                .map(|user| with_member_validator(api, public(user)?, &version(user)))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(success(
                collection(api, USER_ROOT, &route.profile, items),
                route,
                false,
            ));
        }
        let prior = username
            .map(|name| {
                serde_json::from_value::<User>(self.accounts(&json!({"op":"get","username":name}))?)
                    .map_err(|_| Fault::Unavailable)
            })
            .transpose()?;
        if request.method == Method::GET {
            let user = prior.ok_or(Fault::Missing)?;
            return member_response(api, request, public(&user)?, &version(&user), route);
        }
        let revision = prior.as_ref().map(|user| user.revision.as_str());
        if let Some(user) = &prior {
            require_member(api, request, &public(user)?, &version(user))?;
        }
        if request.method == Method::DELETE {
            self.accounts(&json!({
                "op":"user-delete",
                "username":username.ok_or(Fault::Missing)?,
                "actor":actor.map(|id| id.to_string()),
                "revision":revision
            }))?;
            return Ok(no_content());
        }
        let existing = prior
            .as_ref()
            .map_or_else(|| json!({"first_name":""}), |user| user.authoring(snapshot));
        let previous_mailbox = prior.as_ref().map_or(Value::Null, |user| {
            mailbox::summary(snapshot, user.authority.id)
        });
        let mut editable_mailbox = previous_mailbox.as_object().cloned().unwrap_or_default();
        editable_mailbox.remove("pin_configured");
        let mut base = existing.clone();
        base["mailbox"] = Value::Object(editable_mailbox);
        let mut staged = edit(
            request,
            &base,
            if request.method == Method::POST {
                &[
                    "/username",
                    "/first_name",
                    "/roles",
                    "/role_groups",
                    "/enabled",
                    "/password",
                    "/mailbox",
                ]
            } else {
                &[
                    "/first_name",
                    "/roles",
                    "/role_groups",
                    "/enabled",
                    "/password",
                    "/mailbox",
                ]
            },
            &["/password", "/mailbox/pin"],
        )?;
        let fields = staged.authoring.as_object_mut().ok_or(Fault::Invalid)?;
        let name = if let Some(name) = username {
            name.to_owned()
        } else {
            fields
                .remove("username")
                .and_then(|name| {
                    name.as_str()
                        .filter(|name| linux_username(name))
                        .map(str::to_owned)
                })
                .ok_or(Fault::Invalid)?
        };
        let mut pin = None;
        for private in staged.private_edits {
            match (private.slot, private.change) {
                (0, PrivateChange::Set(value)) => {
                    let parsed: Value =
                        serde_json::from_slice(value.as_json()).map_err(|_| Fault::Invalid)?;
                    password(&parsed).ok_or(Fault::Invalid)?;
                    fields.insert("password".into(), parsed);
                }
                (1, change @ PrivateChange::Set(_)) => pin = Some(change),
                (1, PrivateChange::Remove) if fields.get("mailbox").is_none_or(Value::is_null) => {}
                _ => return Err(Fault::Invalid),
            }
        }
        let previous_first_name = existing["first_name"].as_str().unwrap_or_default();
        let first_name = if let Some(value) = fields.get_mut("first_name") {
            let supplied = value
                .as_str()
                .filter(|text| text.chars().count() <= 64 && !text.chars().any(char::is_control))
                .ok_or(Fault::Invalid)?;
            let name = supplied.trim().to_owned();
            *value = json!(name);
            name
        } else if request.method == Method::PATCH {
            fields.insert("first_name".into(), json!(""));
            String::new()
        } else {
            previous_first_name.to_owned()
        };
        let first_name_changed = first_name != previous_first_name;
        let patch = request.method == Method::PATCH;
        let desired_mailbox = fields.remove("mailbox").or_else(|| {
            // Preserve an omitted mailbox while updating the greeting with the account name.
            (!patch && first_name_changed && !previous_mailbox.is_null())
                .then(|| previous_mailbox.clone())
        });
        let mailbox = mailbox::Change::read(
            desired_mailbox,
            &previous_mailbox,
            patch,
            pin,
            first_name_changed,
        )?;
        let identity = prior
            .as_ref()
            .map(|user| user.authority.id)
            .map_or_else(fresh, Ok)?;
        let only_mailbox =
            prior.is_some() && fields.iter().all(|(key, value)| &existing[key] == value);
        let protected_owner = prior.as_ref().is_some_and(|user| !user.authority.managed);
        if protected_owner
            && actor
                .and_then(|id| self.account_authority(id).ok())
                .is_none_or(|actor| actor.managed)
        {
            return Err(Fault::Forbidden);
        }
        let operation = json!({
            "op":if prior.is_some() {"user-edit"} else {"user-create"},
            "username":name,
            "account_id":identity.to_string(),
            "actor":actor.map(|id| id.to_string()),
            "revision":revision,
            "value":staged.authoring
        });
        if mailbox.is_some() && (!only_mailbox || !protected_owner) {
            let mut preflight = operation.clone();
            preflight["validate_only"] = json!(true);
            self.accounts(&preflight)?;
        }
        let apply_account = || {
            if only_mailbox {
                return prior.ok_or(Fault::Missing);
            }
            serde_json::from_value(self.accounts(&operation)?).map_err(|_| Fault::Unavailable)
        };
        let user = if let Some(mailbox) = mailbox {
            backend.write_account_mailbox(
                identity,
                if first_name.is_empty() {
                    &name
                } else {
                    &first_name
                },
                saved.ok_or(Fault::Unavailable)?,
                mailbox,
                apply_account,
            )?
        } else {
            apply_account()?
        };
        let latest = backend.cached.read().map_err(|_| Fault::Storage)?.clone();
        let snapshot = latest.as_deref();
        let document = user.public(api, snapshot)?;
        let revision = format!(
            "{}:{}",
            user.revision,
            snapshot.map_or("", |snapshot| snapshot.revision.as_str())
        );
        member_response(api, request, document, &revision, route)
    }

    fn policy<R: super::Runtime>(
        &self,
        api: &Api,
        backend: &super::Backend<R>,
        request: &AdmittedRequest,
        route: &Route,
        id: Option<Id>,
        actor: Option<Id>,
    ) -> Result<Response<Vec<u8>>, Fault> {
        let (kind, path, profile, writable): (_, _, _, &[_]) =
            if matches!(route.target, Target::AccessRoles | Target::AccessRole) {
                (
                    "roles",
                    "/access/roles/",
                    "access-role",
                    &["/name", "/grants"],
                )
            } else {
                (
                    "role_groups",
                    "/access/role-groups/",
                    "access-role-group",
                    &["/name", "/roles", "/users"],
                )
            };
        let public = |mut config: Value| -> Result<(Value, String), Fault> {
            let revision = config
                .as_object_mut()
                .ok_or(Fault::Unavailable)?
                .remove("revision")
                .and_then(|revision| revision.as_str().map(str::to_owned))
                .ok_or(Fault::Unavailable)?;
            let id = config["id"]
                .as_str()
                .and_then(canonical_id)
                .ok_or(Fault::Unavailable)?;
            let mut links = api.links(&format!("{path}{id}/"), profile);
            links["up"] = api.href(path);
            config["_links"] = links;
            Ok((config, revision))
        };
        if request.method == Method::GET && id.is_none() {
            let result = self.accounts(&json!({"op":"policy-list","kind":kind}))?;
            let rows = result.as_array().ok_or(Fault::Unavailable)?;
            let items = rows
                .iter()
                .map(|row| {
                    let (value, revision) = public(row.clone())?;
                    with_member_validator(api, value, &revision)
                })
                .collect::<Result<Vec<_>, Fault>>()?;
            return Ok(success(
                collection(api, path, &route.profile, items),
                route,
                false,
            ));
        }
        let prior = id
            .map(|id| {
                public(self.accounts(&json!({"op":"policy-get","kind":kind,"id":id.to_string()}))?)
            })
            .transpose()?;
        if request.method == Method::GET {
            let (body, revision) = prior.ok_or(Fault::Missing)?;
            return member_response(api, request, body, &revision, route);
        }
        if let Some((body, revision)) = &prior {
            require_member(api, request, body, revision)?;
        }
        let revision = prior.as_ref().map(|(_, revision)| revision);
        if request.method == Method::DELETE {
            self.accounts(&json!({
                "op":"policy-delete", "id":id.map(|id| id.to_string()), "kind":kind, "actor":actor.map(|id| id.to_string()), "revision":revision
            }))?;
            return Ok(no_content());
        }
        let prior_body = prior.as_ref().map_or_else(
            || json!({}),
            |(body, _)| {
                if kind == "roles" {
                    json!({"name":body["name"], "grants":body["grants"]})
                } else {
                    json!({"name":body["name"], "roles":body["roles"], "users":body["users"]})
                }
            },
        );
        let mut staged = edit(request, &prior_body, writable, &[])?;
        if kind == "role_groups"
            && request.method == Method::PATCH
            && staged.authoring.get("users").is_none()
        {
            staged.authoring["users"] = json!([]);
        }
        if let Some(grants) = staged.authoring["grants"].as_array() {
            let snapshot = backend.cached.read().map_err(|_| Fault::Storage)?;
            for grant in grants {
                if let Some(reference) = grant.get("port") {
                    let port = reference
                        .as_str()
                        .and_then(canonical_id)
                        .ok_or(Fault::Invalid)?;
                    if !registered_port(snapshot.as_deref(), port) {
                        return Err(Fault::Invalid);
                    }
                }
            }
        }
        let (body, revision) = public(self.accounts(&json!({
            "op":if prior.is_some() {"policy-edit"} else {"policy-create"},
            "id":id.map(|id| id.to_string()), "kind":kind, "actor":actor.map(|id| id.to_string()), "revision":revision, "value":staged.authoring
        }))?)?;
        member_response(api, request, body, &revision, route)
    }

    fn keys(
        &self,
        api: &Api,
        store: &ManagedStore,
        request: &AdmittedRequest,
        route: &Route,
        id: Option<Id>,
    ) -> Result<Response<Vec<u8>>, Fault> {
        let id = id.map(|id| id.to_string());
        match (request.method.clone(), id.as_deref()) {
            (Method::GET, Some(id)) => self.with_keys(store, |roster| {
                let row = public_key(api, id, roster.items.get(id).ok_or(Fault::Missing)?);
                Ok(success(row, route, false))
            }),
            (Method::GET, None) => self.with_keys(store, |roster| {
                let items = roster
                    .items
                    .iter()
                    .map(|(id, key)| public_key(api, id, key))
                    .collect();
                Ok(success(
                    collection(api, KEY_ROOT, &route.profile, items),
                    route,
                    false,
                ))
            }),
            (Method::POST, None) => {
                let value = rptadv_json::decode_value(request.body.as_bytes())
                    .map_err(|_| Fault::Invalid)?;
                if value.as_object().is_none_or(|fields| fields.len() != 1) {
                    return Err(Fault::Invalid);
                }
                let name = value["name"]
                    .as_str()
                    .and_then(key_name)
                    .ok_or(Fault::Invalid)?;
                self.change_keys(store, |roster| {
                    let (id, token) = roster.issue(name)?;
                    let mut row = public_key(api, &id, &roster.items[&id]);
                    row["token"] = json!(token.as_str());
                    let mut reply = success(row, route, true);
                    reply.headers_mut().insert(
                        "cache-control",
                        "no-store, no-transform".parse().expect("key cache policy"),
                    );
                    Ok(reply)
                })
            }
            (Method::DELETE, Some(id)) => self.change_keys(store, |roster| {
                roster.items.remove(id).ok_or(Fault::Missing)?;
                Ok(no_content())
            }),
            _ => Err(Fault::Method),
        }
    }
}

#[cfg(test)]
impl<R: super::Runtime> super::Coordinator<R> {
    /// Deliver a listener-admitted request directly to the access handler.
    pub(crate) fn fixture_deliver_to_access_handler(&self, request: AdmittedRequest) {
        assert!(request.browser_principal().is_some());
        let path = request.target.path();
        let (route, params) = self.api.lookup(path).expect("registered fixture route");
        let reply = self
            .access
            .as_ref()
            .expect("fixture account broker")
            .request(&self.api, &self.backend, &request, route, params)
            .unwrap_or_else(|fault| {
                let relative = &path[self.api.mount.len()..];
                super::error_response(&self.api, relative, &route.profile, fault, Some(route))
            });
        request.respond(reply);
    }
}

#[cfg(test)]
impl Access {
    pub(crate) fn fixture_policy_edit(&self, grants: Value) -> Result<Value, Fault> {
        self.accounts(&json!({
            "op": "policy-edit",
            "kind": "roles",
            "value": {"name": "Operator", "grants": grants}
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_link_commands_distinguish_view_link_and_port_permissions() {
        use rpt_advanced_core::{
            command::{Command, LinkAction as L},
            command_language::Action,
        };

        for (action, without_grants, link_operator, port_editor) in [
            (L::Status, true, true, true),
            (L::Message, true, true, true),
            (L::Transceive, false, true, false),
            (L::DisconnectPermanentAll, false, true, false),
            (L::ParrotEnable, false, false, true),
            (L::ParrotDisable, false, false, true),
            (L::AdminUnlock, false, false, false),
            (L::AdminLock, false, false, false),
            (L::PadTest, false, false, false),
            (L::RemoteBase, false, false, false),
        ] {
            let command = Action::Link(Command {
                action,
                node: "".into(),
            });
            for (link, configuration, allowed) in [
                (false, false, without_grants),
                (true, false, link_operator),
                (false, true, port_editor),
                (true, true, link_operator || port_editor),
            ] {
                assert_eq!(
                    browser_dtmf_action_allowed(&command, link, configuration, true, true),
                    allowed,
                    "{action:?} with link={link} configuration={configuration}",
                );
            }
        }
    }

    #[test]
    fn public_access_fields_validate_each_independent_constraint() {
        let local_socket = std::env::temp_dir().join("accounts.sock");
        let parent_path = local_socket.join("..").join("accounts.sock");
        for (account_socket, issuer, accepted) in [
            (local_socket.clone(), "https://fixture.local", true),
            (
                PathBuf::from("accounts.sock"),
                "https://fixture.local",
                false,
            ),
            (parent_path, "https://fixture.local", false),
            (local_socket.clone(), "not an issuer URL", false),
            (local_socket.clone(), "https://", false),
            (local_socket.clone(), "https://:443/", false),
            (local_socket.clone(), "file:///accounts", false),
            (local_socket.clone(), "http://fixture.local", false),
            (
                local_socket.clone(),
                "https://operator@fixture.local",
                false,
            ),
            (
                local_socket.clone(),
                "https://fixture.local?mode=test",
                false,
            ),
            (local_socket, "https://fixture.local#user", false),
        ] {
            assert_eq!(
                AccessProvisioning {
                    account_socket,
                    issuer: issuer.into()
                }
                .valid(),
                accepted
            );
        }

        let exact_name = "é".repeat(80);
        assert_eq!(key_name(&exact_name), Some(exact_name));
        for name in [
            "  ".to_owned(),
            "é".repeat(81),
            "key\u{0007}name".to_owned(),
        ] {
            assert_eq!(key_name(&name), None);
        }
        assert_eq!(key_name("  Test label  ").as_deref(), Some("Test label"));

        let exact = json!("é".repeat(256));
        assert_eq!(password(&exact).unwrap().len(), 512);
        for input in [
            json!(null),
            json!(""),
            json!("é".repeat(257)),
            json!("two\nlines"),
        ] {
            assert_eq!(password(&input), None);
        }
    }

    #[test]
    fn port_collection_and_member_route_guards_keep_their_distinct_edit_scopes() {
        use rpt_advanced_core::config::resources::candidate::ResourceKind::Metadata;

        let port = fresh().unwrap();
        let site = Parameters::default();
        let scoped = Parameters {
            port: Some(port),
            ..site
        };
        let authority = |permission, scope: Option<Id>| AccountAuthority {
            id: fresh().unwrap(),
            username: "operator".into(),
            managed: true,
            enabled: true,
            effective_grants: vec![Grant {
                permission,
                port: scope.map(|id| id.to_string()),
            }],
        };
        let operator = authority(Permission::PortConfiguration, Some(port));
        let site_editor = authority(Permission::SiteAdministration, None);
        let port_manager = authority(Permission::PortManagement, None);
        for (target, parameters, method, editor) in [
            (
                Target::Collection(Metadata),
                site,
                Method::POST,
                &port_manager,
            ),
            (Target::Metadata, scoped, Method::DELETE, &port_manager),
            (Target::Metadata, scoped, Method::PUT, &operator),
            (Target::Metadata, scoped, Method::PATCH, &operator),
            (Target::Metadata, site, Method::PUT, &site_editor),
        ] {
            assert_eq!(route_authority(editor, target, parameters, &method), Ok(()));
        }
        for (target, parameters, method, editor) in [
            (
                Target::Collection(Metadata),
                site,
                Method::POST,
                &site_editor,
            ),
            (
                Target::Collection(Metadata),
                site,
                Method::PUT,
                &port_manager,
            ),
            (
                Target::Collection(Metadata),
                site,
                Method::DELETE,
                &port_manager,
            ),
            (Target::Metadata, scoped, Method::DELETE, &operator),
            (Target::Metadata, site, Method::DELETE, &port_manager),
            (Target::Metadata, site, Method::PATCH, &operator),
        ] {
            assert_eq!(
                route_authority(editor, target, parameters, &method),
                Err(Fault::Forbidden)
            );
        }
    }

    struct KeyTestDirectory(PathBuf);

    impl KeyTestDirectory {
        fn new(id: Id) -> Self {
            use std::os::unix::fs::DirBuilderExt;

            let path = std::env::temp_dir().join(format!("rptak-{id}"));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .unwrap();
            Self(path)
        }
    }

    impl Drop for KeyTestDirectory {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn key_store() -> (KeyTestDirectory, ManagedStore, Access) {
        use rptadv_peer_support::working_files::{CaptureLimits, WorkingFiles};

        let store_id = fresh().unwrap();
        let root = KeyTestDirectory::new(store_id);
        WorkingFiles::provision(&root.0, store_id.uuid()).unwrap();
        let limits = CaptureLimits {
            max_paths: 16,
            max_path_bytes: 256,
            max_file_bytes: LIMIT,
            max_total_bytes: 2 * LIMIT,
        };
        let store = ManagedStore::open(&root.0, store_id, limits).unwrap();
        let access = Access::new(AccessProvisioning {
            account_socket: root.0.join("unused.sock"),
            issuer: "https://fixture.local".into(),
        });
        (root, store, access)
    }

    #[test]
    fn api_key_issuance_at_capacity_preserves_the_saved_roster() {
        let (_root, store, access) = key_store();
        let label = "\u{1f4fb}".repeat(80);
        assert_eq!(key_name(&label).as_deref(), Some(label.as_str()));
        let entry = |index: usize| {
            (
                format!("42000000-0000-4000-8000-{index:012x}"),
                Key {
                    name: label.clone(),
                    digest: "0".repeat(64),
                },
            )
        };
        let mut items = BTreeMap::from([entry(0)]);
        // An additional entry takes the same bytes as the first, minus the
        // extra map delimiter counted when serializing a one-entry map.
        let row_bytes = serde_json::to_vec(&items).unwrap().len() - 1;
        let capacity = (LIMIT as usize - 1) / row_bytes;
        items.extend((1..capacity).map(entry));
        let saved = serde_json::to_vec(&items).unwrap();
        assert!(saved.len() <= LIMIT as usize);
        assert!(saved.len() + row_bytes > LIMIT as usize);
        {
            let edit = store.files.try_edit().unwrap();
            edit.replace_access_keys(None, &saved, LIMIT).unwrap();
        }

        let count = || {
            access
                .with_keys(&store, |roster| Ok(roster.items.len()))
                .unwrap()
        };
        assert_eq!(count(), capacity);
        assert_eq!(
            access.change_keys(&store, |roster| roster.issue(label.clone()).map(|_| ())),
            Err(Fault::Storage)
        );
        assert!(access.keys.lock().unwrap().is_none());
        assert!(
            store
                .files
                .try_edit()
                .unwrap()
                .read_access_keys(LIMIT)
                .unwrap()
                == Some(saved)
        );
        assert_eq!(count(), capacity);

        let first = entry(0).0;
        access
            .change_keys(&store, |roster| {
                roster
                    .items
                    .remove(&first)
                    .map(|_| ())
                    .ok_or(Fault::Missing)
            })
            .unwrap();
        assert_eq!(count(), capacity - 1);
        access
            .change_keys(&store, |roster| roster.issue(label).map(|_| ()))
            .unwrap();
        assert_eq!(count(), capacity);
    }

    #[test]
    fn api_key_issuance_with_unconfirmed_durability_returns_no_key() {
        use std::{env, fs, os::fd::AsRawFd};

        const CHILD: &str = "RPTADV_TEST_KEY_ROSTER_SYNC_CHILD";
        const SELECTOR: &str = "management::access::tests::api_key_issuance_with_unconfirmed_durability_returns_no_key";
        if env::var_os(CHILD).is_none() {
            crate::fixture::run_native_preload(
                SELECTOR,
                CHILD,
                r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

static _Thread_local struct stat roster_directory;
static _Thread_local bool armed;
static _Thread_local bool refused;

int rptadv_test_arm_roster_sync(int fd) {
    struct stat roster;
    if (fstat(fd, &roster_directory) != 0 || !S_ISDIR(roster_directory.st_mode))
        return -1;
    if (fstatat(fd, "access-keys.json", &roster, AT_SYMLINK_NOFOLLOW) == 0 || errno != ENOENT)
        return -1;
    armed = true;
    refused = false;
    return 0;
}

int rptadv_test_roster_sync_refused(void) {
    return refused;
}

int fsync(int fd) {
    int saved_errno = errno;
    struct stat directory;
    struct stat roster;
    if (armed && fstat(fd, &directory) == 0 &&
        directory.st_dev == roster_directory.st_dev &&
        directory.st_ino == roster_directory.st_ino &&
        fstatat(fd, "access-keys.json", &roster, AT_SYMLINK_NOFOLLOW) == 0 &&
        S_ISREG(roster.st_mode)) {
        armed = false;
        refused = true;
        errno = EIO;
        return -1;
    }
    int (*canonical)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!canonical)
        abort();
    errno = saved_errno;
    return canonical(fd);
}
"#,
            );
            return;
        }

        let (root, store, access) = key_store();
        let directory = fs::File::open(&root.0).unwrap();
        assert!(
            access
                .with_keys(&store, |roster| Ok(roster.items.is_empty()))
                .unwrap()
        );
        let process = libloading::os::unix::Library::this();
        // SAFETY: only the exact test child loads the fixture above. Both
        // symbols use its C signatures and it borrows the directory descriptor.
        let (arm, refused) = unsafe {
            (
                process
                    .get::<unsafe extern "C" fn(libc::c_int) -> libc::c_int>(
                        b"rptadv_test_arm_roster_sync\0",
                    )
                    .unwrap(),
                process
                    .get::<unsafe extern "C" fn() -> libc::c_int>(
                        b"rptadv_test_roster_sync_refused\0",
                    )
                    .unwrap(),
            )
        };
        assert_eq!(unsafe { arm(directory.as_raw_fd()) }, 0);
        let label = "Fixture key";
        let issued = access.change_keys(&store, |roster| roster.issue(label.into()));
        assert_eq!(unsafe { refused() }, 1);
        assert_eq!(issued.err(), Some(Fault::DurabilityUnknown));
        assert!(access.keys.lock().unwrap().is_none());

        // The rename took effect, so reconcile the undelivered entry before retrying.
        let undelivered = access
            .with_keys(&store, |roster| {
                assert_eq!(roster.items.len(), 1);
                let (id, key) = roster.items.first_key_value().unwrap();
                assert_eq!(key.name, label);
                Ok(id.clone())
            })
            .unwrap();
        access
            .change_keys(&store, |roster| {
                roster
                    .items
                    .remove(&undelivered)
                    .map(|_| ())
                    .ok_or(Fault::Missing)
            })
            .unwrap();
        let (replacement, token) = access
            .change_keys(&store, |roster| roster.issue(label.into()))
            .unwrap();
        assert_ne!(replacement, undelivered);
        assert_eq!(
            access.machine(&store, token.as_str()).unwrap(),
            ServiceId::new(&format!("api-key-{replacement}")).unwrap()
        );
        assert!(
            access
                .with_keys(&store, |roster| Ok(roster.items.len() == 1))
                .unwrap()
        );
    }

    #[test]
    fn broker_read_checks_its_reply_budget_and_maps_declared_errors() {
        use std::{fs, os::unix::net::UnixListener, thread};

        let folder = std::env::temp_dir().join(format!("rpt-accounts-{}", fresh().unwrap()));
        fs::create_dir(&folder).unwrap();
        let socket = folder.join("accounts.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let access = Access::new(AccessProvisioning {
            account_socket: socket,
            issuer: "https://fixture.local".into(),
        });
        let operation = json!({"op":"get","username":"operator"});
        let initial_revision = access.authority_revision();
        let active = fresh().unwrap();
        let account = |id: Id, username: &str, enabled: bool, permission: &str| {
            json!({
                "account_id":id.to_string(), "username":username,
                "enabled":enabled, "managed":true,
                "effective_grants":[{"permission":permission}]
            })
        };
        let roster = json!({"result":[
            account(active, "reader", true, "web_console"),
            account(fresh().unwrap(), "suspended", false, "web_console"),
            account(fresh().unwrap(), "revoked", true, "radio_listen")
        ]});

        let mut bounded = br#"{"result":{"name":"operator"}}"#.to_vec();
        bounded.resize(LIMIT as usize, b' ');
        let mut excessive = bounded.clone();
        excessive.push(b' ');
        let replies = [
            (bounded, Ok(json!({"name":"operator"}))),
            (excessive, Err(Fault::Unavailable)),
            (br#"{"error":"missing"}"#.to_vec(), Err(Fault::Missing)),
            (br#"{"error":"invalid"}"#.to_vec(), Err(Fault::Invalid)),
            (
                br#"{"error":"unknown_result"}"#.to_vec(),
                Err(Fault::Unavailable),
            ),
        ];
        thread::scope(|scope| {
            let operation = &operation;
            let replies = &replies;
            scope.spawn(move || {
                for (reply, _) in replies {
                    let (mut client, _) = listener.accept().unwrap();
                    let mut request = Vec::new();
                    client.read_to_end(&mut request).unwrap();
                    assert_eq!(rptadv_json::decode_value(&request).unwrap(), *operation);
                    client.write_all(reply).unwrap();
                }
                let (mut client, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                client.read_to_end(&mut request).unwrap();
                assert_eq!(
                    rptadv_json::decode_value(&request).unwrap(),
                    json!({"op":"list"})
                );
                client
                    .write_all(&serde_json::to_vec(&roster).unwrap())
                    .unwrap();
            });
            for (_, expected) in replies {
                assert_eq!(&access.accounts(operation), expected);
                assert_eq!(access.authority_revision(), initial_revision);
            }
            assert_eq!(access.status_readers().unwrap(), [active].into());
        });
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn broker_user_projection_refuses_an_invalid_public_path_name() {
        let api = Api::with_access_owner("/review/v1", false, false, true).unwrap();
        let mut user = User {
            authority: AccountAuthority {
                id: fresh().unwrap(),
                username: "valid-fixture".into(),
                managed: true,
                enabled: true,
                effective_grants: Vec::new(),
            },
            first_name: Some("Operator".into()),
            roles: Vec::new(),
            role_groups: Vec::new(),
            revision: "fixture".into(),
        };
        let public = user.public(&api, None).unwrap();
        assert_eq!(public["first_name"], "Operator");
        assert_eq!(
            public["_links"]["self"]["href"],
            "/review/v1/access/users/valid-fixture/"
        );
        for name in ["", "two names", "UPPER"] {
            user.authority.username = name.into();
            assert_eq!(user.public(&api, None), Err(Fault::Unavailable));
        }
    }

    #[test]
    fn per_port_grant_does_not_grant_site_or_other_radio_control() {
        let port = fresh().unwrap();
        let mut authority = AccountAuthority {
            id: fresh().unwrap(),
            username: "operator".into(),
            managed: true,
            enabled: true,
            effective_grants: vec![
                Grant {
                    permission: Permission::WebConsole,
                    port: None,
                },
                Grant {
                    permission: Permission::RadioDtmf,
                    port: Some(port.to_string()),
                },
                Grant {
                    permission: Permission::PortConfiguration,
                    port: Some(port.to_string()),
                },
                Grant {
                    permission: Permission::AnnouncementManagement,
                    port: None,
                },
            ],
        };
        assert!(authority.permits(Permission::RadioDtmf, Some(port)));
        assert!(!authority.permits(Permission::RadioDtmf, None));
        assert!(!authority.permits(Permission::RadioDtmf, Some(fresh().unwrap())));
        assert!(authority.permits(Permission::AnnouncementManagement, None));
        assert!(authority.permits(Permission::AnnouncementManagement, Some(port)));
        let dtmf = json!({
            "submitted": true,
            "expected_active_revision": "current",
            "action": {"action":"execute_dtmf","digits":"*70#"},
            "targets": [port.to_string()],
        });
        assert_eq!(operation_authority(&authority, &dtmf), Ok(()));
        let mut mixed_ports = dtmf.clone();
        mixed_ports["targets"] = json!([port.to_string(), fresh().unwrap().to_string()]);
        assert_eq!(
            operation_authority(&authority, &mixed_ports),
            Err(Fault::Forbidden)
        );
        let link = json!({"action":{"action":"connect"},"targets":[port.to_string()]});
        assert_eq!(
            operation_authority(&authority, &link),
            Err(Fault::Forbidden)
        );

        let other = fresh().unwrap();
        use rpt_advanced_core::config::resources::candidate::ResourceKind::Announcement;
        let sessions = |port| Parameters {
            port: Some(port),
            ..Default::default()
        };
        let listen = |authority: &AccountAuthority, port| {
            route_authority(
                authority,
                Target::WebRtcSessions,
                sessions(port),
                &Method::GET,
            )
        };
        assert_eq!(listen(&authority, port), Err(Fault::Forbidden));
        authority.effective_grants.push(Grant {
            permission: Permission::RadioListen,
            port: Some(port.to_string()),
        });
        assert_eq!(listen(&authority, port), Ok(()));
        assert_eq!(listen(&authority, other), Err(Fault::Forbidden));

        assert_eq!(
            route_authority(
                &authority,
                Target::Collection(Announcement),
                sessions(port),
                &Method::POST,
            ),
            Ok(())
        );
        let message = |port: Id| {
            json!({
                "action":{"action":"message","message":"Testing","destination":"local"},
                "targets":[port.to_string()]
            })
        };
        assert_eq!(operation_authority(&authority, &message(port)), Ok(()));
        assert_eq!(
            operation_authority(&authority, &message(other)),
            Err(Fault::Forbidden)
        );

        let apply = json!({
            "submitted": true,
            "action": {"action":"apply_configuration"},
            "desired_etag": "\"current\"",
        });
        assert_eq!(
            operation_authority(&authority, &apply),
            Err(Fault::Forbidden)
        );
        authority.effective_grants.push(Grant {
            permission: Permission::SiteAdministration,
            port: None,
        });
        assert_eq!(operation_authority(&authority, &apply), Ok(()));
        for action in ["restart_controller", "reboot_system"] {
            let operation = json!({"action":{"action":action}});
            assert_eq!(
                operation_authority(&authority, &operation),
                Ok(()),
                "{action}"
            );
        }
        authority
            .effective_grants
            .retain(|grant| grant.permission != Permission::WebConsole);
        assert_eq!(
            operation_authority(&authority, &dtmf),
            Err(Fault::Forbidden)
        );
    }

    #[test]
    fn managed_account_administration_reads_mailboxes_but_cannot_edit_store_credentials() {
        use rpt_advanced_core::config::resources::candidate::ResourceKind::Mailbox;
        let mut authority = AccountAuthority {
            id: fresh().unwrap(),
            username: "operator".into(),
            managed: true,
            enabled: true,
            effective_grants: vec![Grant {
                permission: Permission::WebConsole,
                port: None,
            }],
        };
        let member = Parameters {
            member: Some(fresh().unwrap()),
            ..Default::default()
        };
        assert_eq!(
            route_authority(&authority, Target::Member(Mailbox), member, &Method::GET),
            Err(Fault::Forbidden)
        );
        authority.effective_grants.push(Grant {
            permission: Permission::AccountAdministration,
            port: None,
        });
        for (target, params) in [
            (Target::Collection(Mailbox), Parameters::default()),
            (Target::Member(Mailbox), member),
        ] {
            assert_eq!(
                route_authority(&authority, target, params, &Method::GET),
                Ok(())
            );
        }
        assert_eq!(
            route_authority(
                &authority,
                Target::Credentials(Mailbox),
                member,
                &Method::PATCH
            ),
            Err(Fault::Forbidden)
        );
        let owner = AccountAuthority {
            id: fresh().unwrap(),
            username: "owner".into(),
            managed: false,
            ..authority
        };
        assert_eq!(
            route_authority(&owner, Target::Credentials(Mailbox), member, &Method::PATCH),
            Ok(())
        );
    }

    #[test]
    fn topology_and_account_lifecycle_are_independent_of_edit_access() {
        use rpt_advanced_core::config::resources::candidate::ResourceKind;
        let port = Parameters {
            port: Some(fresh().unwrap()),
            ..Default::default()
        };
        let site = Parameters::default();
        let mut operator = AccountAuthority {
            id: fresh().unwrap(),
            username: "operator".into(),
            managed: true,
            enabled: true,
            effective_grants: [
                Permission::AccountAdministration,
                Permission::SiteAdministration,
                Permission::PortConfiguration,
                Permission::LinkControl,
                Permission::AnnouncementManagement,
                Permission::RadioDtmf,
            ]
            .into_iter()
            .map(|permission| Grant {
                permission,
                port: None,
            })
            .collect(),
        };
        for (target, scope, method) in [
            (Target::AccessUsers, site, Method::POST),
            (Target::AccessUser, site, Method::DELETE),
            (
                Target::Collection(ResourceKind::Metadata),
                site,
                Method::POST,
            ),
            (Target::Metadata, port, Method::DELETE),
            (Target::ApiKeys, site, Method::POST),
        ] {
            assert_eq!(
                route_authority(&operator, target, scope, &method),
                Err(Fault::Forbidden)
            );
        }
        assert_eq!(
            route_authority(&operator, Target::AccessUser, site, &Method::PATCH),
            Ok(())
        );
        assert_eq!(
            route_authority(&operator, Target::Metadata, port, &Method::PATCH),
            Ok(())
        );
        operator.effective_grants.push(Grant {
            permission: Permission::PortManagement,
            port: None,
        });
        assert_eq!(
            route_authority(&operator, Target::Metadata, port, &Method::DELETE),
            Ok(())
        );
        assert_eq!(
            route_authority(&operator, Target::ApiKeys, site, &Method::POST),
            Ok(())
        );
        assert_eq!(
            route_authority(&operator, Target::AccessUsers, site, &Method::POST),
            Err(Fault::Forbidden)
        );
        operator.effective_grants.push(Grant {
            permission: Permission::AccountLifecycle,
            port: None,
        });
        assert_eq!(
            route_authority(&operator, Target::AccessUsers, site, &Method::POST),
            Ok(())
        );
    }

    #[test]
    fn browser_dtmf_does_not_confer_link_or_radio_configuration_permissions() {
        use rpt_advanced_core::command_language::CommandLanguage;
        let language = CommandLanguage::standard();
        for (digits, allowed) in [
            ("*70", true),
            ("*350001", false),
            ("*6998", true),
            ("*664", false),
        ] {
            let action = language.match_completed(digits).unwrap().decode().unwrap();
            assert_eq!(
                browser_dtmf_action_allowed(&action, false, false, false, false),
                allowed,
                "{digits}"
            );
            assert!(
                browser_dtmf_action_allowed(&action, true, true, true, true),
                "{digits}"
            );
        }
        for digits in ["*802", "*803", "*82"] {
            let action = language.match_completed(digits).unwrap().decode().unwrap();
            assert!(
                !browser_dtmf_action_allowed(&action, true, true, true, true),
                "{digits}"
            );
        }
    }

    #[test]
    fn browser_command_authority_keeps_operating_and_configuration_grants_separate() {
        use rpt_advanced_core::{
            command_language::{CommandSource, InvocationContext, prepare_runtime_action},
            config::resources::candidate::ResourceScope,
            runtime::{GenerationSettings, NodeHost, RuntimeGeneration},
        };

        let port = fresh().unwrap();
        let other = fresh().unwrap();
        let operator = AccountAuthority {
            id: fresh().unwrap(),
            username: "operator".into(),
            managed: true,
            enabled: true,
            effective_grants: vec![Grant {
                permission: Permission::RadioDtmf,
                port: Some(port.to_string()),
            }],
        };
        let access = Access::new(AccessProvisioning {
            account_socket: "/run/fixture/accounts.sock".into(),
            issuer: "https://fixture.local".into(),
        });
        let generation = RuntimeGeneration::prepare(
            1,
            GenerationSettings {
                node: port.to_string(),
                device: "fixture".into(),
                receive_maximum: 480,
                transmit_maximum: 480,
                squelch_delay_ms: 0,
                status_snapshot_interval_ms: 100,
            },
            (),
            (),
        )
        .unwrap();
        let mut host = NodeHost::new(generation);
        let mut context = |authority: &AccountAuthority| InvocationContext {
            owner: ResourceScope::Port(port),
            generation: Arc::new(host.control().work().unwrap()),
            requires_grant: false,
            source: CommandSource::Management("operator".into()),
            authorization: Some(access.command_authorization(
                authority,
                access.authority_revision(),
                port,
            )),
        };
        for (body, permission, site) in [
            (
                json!({"action":"phone_hangup"}),
                Permission::LinkControl,
                false,
            ),
            (
                json!({"action":"message","message":"Testing","destination":"local"}),
                Permission::PortConfiguration,
                false,
            ),
            (
                json!({"action":"set_telemetry_enabled","kind":"announcement","name":"net-id","enabled":true}),
                Permission::AnnouncementManagement,
                false,
            ),
            (
                json!({"action":"set_telemetry_enabled","kind":"identifier","name":"net-id","enabled":true}),
                Permission::PortConfiguration,
                false,
            ),
            (
                json!({"action":"reset_alarm","name":"door"}),
                Permission::SiteAdministration,
                true,
            ),
        ] {
            let action = prepare_runtime_action(&body).unwrap();
            assert!(action.admit(&context(&operator), false).is_err(), "{body}");
            let mut permitted = operator.clone();
            permitted.effective_grants.push(Grant {
                permission,
                port: Some(other.to_string()),
            });
            assert!(action.admit(&context(&permitted), false).is_err(), "{body}");
            permitted.effective_grants.last_mut().unwrap().port = (!site).then(|| port.to_string());
            assert!(action.admit(&context(&permitted), false).is_ok(), "{body}");
        }
        let status = prepare_runtime_action(&json!({"action":"link_status"})).unwrap();
        let retained = context(&operator);
        assert!(status.admit(&retained, false).is_ok());
        access.revision.fetch_add(1, Ordering::Release);
        assert!(status.admit(&retained, false).is_err());
        assert!(status.admit(&context(&operator), false).is_ok());
    }

    #[test]
    fn uncertain_account_writes_invalidate_existing_authority() {
        let path = std::env::temp_dir().join(format!("rptadv-access-{}", fresh().unwrap()));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let broker = std::thread::spawn(move || {
            for response in [
                "broken",
                "broken",
                r#"{"error":"exists"}"#,
                r#"{"result":{"enabled":true}}"#,
                r#"{"error":"referenced"}"#,
                r#"{"error":"stale"}"#,
                r#"{"error":"invalid"}"#,
                r#"{"error":"unavailable"}"#,
            ] {
                let (mut peer, _) = listener.accept().unwrap();
                peer.read_to_end(&mut Vec::new()).unwrap();
                peer.write_all(response.as_bytes()).unwrap();
            }
        });
        let access = Access::new(AccessProvisioning {
            account_socket: path.clone(),
            issuer: "https://fixture.local".into(),
        });
        let check = |op: Value| {
            let before = access.authority_revision();
            let result = access.accounts(&op);
            (result.err(), access.authority_revision() - before)
        };
        let uncertain = check(json!({"op":"policy-edit"}));
        let preflight = check(json!({"op":"user-edit","validate_only":true}));
        let duplicate = check(json!({"op":"user-create"}));
        let success = check(json!({"op":"user-edit"}));

        let role = fresh().unwrap().to_string();
        let revision = "a".repeat(64);
        let remove =
            json!({"op":"policy-delete","kind":"roles","id":role,"actor":null,"revision":revision});
        let edit = |name: &str| {
            json!({
                "op":"policy-edit","kind":"roles","id":role,"actor":null,"revision":revision,
                "value":{"name":name,"grants":[]}
            })
        };
        for (request, status, code, changes) in [
            (remove.clone(), 409, "conflict", 0),
            (remove, 412, "precondition_failed", 0),
            (edit(""), 422, "invalid_resource", 0),
            (edit("Radio operators"), 503, "unavailable", 1),
        ] {
            let (fault, increments) = check(request);
            let (actual, actual_code) = fault.expect("policy write should fail").wire();
            assert_eq!(
                (actual.as_u16(), actual_code, increments),
                (status, code, changes)
            );
        }
        broker.join().unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(uncertain, (Some(Fault::Unavailable), 1));
        assert_eq!(preflight, (Some(Fault::Unavailable), 0));
        assert_eq!(duplicate, (Some(Fault::AccountExists), 0));
        assert_eq!(success, (None, 1));
    }

    #[test]
    fn an_issued_key_is_opaque_and_revocation_survives_reload() {
        let mut roster = KeyRoster::default();
        let (id, token) = roster.issue("Application".into()).unwrap();
        assert_eq!(roster.verify(&token), Some(id.as_str()));
        let encoded = serde_json::to_vec(&roster.items).unwrap();
        assert!(!String::from_utf8_lossy(&encoded).contains(token.as_str()));
        let mut loaded = KeyRoster::decode(Some(encoded)).unwrap();
        assert_eq!(loaded.verify(&token), Some(id.as_str()));
        assert_eq!(loaded.verify(&format!("{}X", token.as_str())), None);
        loaded.items.remove(&id).unwrap();
        let revoked = KeyRoster::decode(Some(serde_json::to_vec(&loaded.items).unwrap())).unwrap();
        assert_eq!(revoked.verify(&token), None);
    }

    #[test]
    fn provisioned_account_authority_requires_an_absolute_socket_and_https_issuer() {
        let provision = |account_socket: &str, issuer: &str| AccessProvisioning {
            account_socket: account_socket.into(),
            issuer: issuer.into(),
        };
        assert!(provision("/run/rptadv/account.sock", "https://login.example/realm").valid());
        for (socket, issuer) in [
            ("account.sock", "https://login.example"),
            ("/run/rptadv/../account.sock", "https://login.example"),
            ("/run/account.sock", "not a URL"),
            ("/run/account.sock", "http://login.example"),
            ("/run/account.sock", "https://operator@login.example"),
            ("/run/account.sock", "https://:password@login.example"),
            ("/run/account.sock", "https://login.example/?realm=local"),
            ("/run/account.sock", "https://login.example/#realm"),
        ] {
            assert!(!provision(socket, issuer).valid(), "{socket} {issuer}");
        }
    }

    #[test]
    fn malformed_key_rosters_fail_closed() {
        let id = "00000000-0000-4000-8000-000000000001";
        let digest = "0".repeat(64);
        assert!(KeyRoster::decode(None).unwrap().items.is_empty());
        for bytes in [
            b"not JSON".to_vec(),
            serde_json::to_vec(&json!({(id):{"name":"one"}})).unwrap(),
            serde_json::to_vec(&json!({"malformed":{"name":"one","digest":digest}})).unwrap(),
            serde_json::to_vec(&json!({(id):{"name":"\t","digest":digest}})).unwrap(),
            serde_json::to_vec(&json!({(id):{"name":"one","digest":"0"}})).unwrap(),
            serde_json::to_vec(&json!({(id):{"name":"one","digest":"x".repeat(64)}})).unwrap(),
        ] {
            assert_eq!(KeyRoster::decode(Some(bytes)).err(), Some(Fault::Storage));
        }
    }
}

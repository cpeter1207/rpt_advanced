//! Linux account administration and separately owned opaque REST credentials.
use super::{AdmittedRequest, Api, Fault, Id, ManagedStore, Route, Target, fresh, hex, response};
use rpt_advanced_core::management::routes::{Parameters, linux_username};
use rptadv_peer_support::{
    https::{BrowserPrincipal, Method, Response, ServiceId, StatusCode},
    working_files::immutable::{InstallError, artifact_sha256},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::{Component, PathBuf},
    sync::Mutex,
    time::Duration,
};
use zeroize::Zeroizing;

const USER_ROOT: &str = "/access/users/";
const KEY_ROOT: &str = "/access/api-keys/";
const LIMIT: u64 = 1024 * 1024;

#[derive(Deserialize)]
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
                url.scheme() == "https"
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
    }
}

pub(super) struct Access {
    config: AccessProvisioning,
    keys: Mutex<Option<KeyRoster>>,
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

fn public_user(api: &Api, name: &str, managed: bool) -> Value {
    let mut links = api.links(&format!("{USER_ROOT}{name}/"), "access-user");
    links["up"] = api.href(USER_ROOT);
    json!({"username":name,"managed":managed,"_links":links})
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

#[derive(Deserialize)]
struct User {
    username: String,
    managed: bool,
}

impl User {
    fn public(&self, api: &Api) -> Result<Value, Fault> {
        if !linux_username(&self.username) {
            return Err(Fault::Unavailable);
        }
        Ok(public_user(api, &self.username, self.managed))
    }
}

impl Access {
    pub(super) fn new(config: AccessProvisioning) -> Self {
        Self {
            config,
            keys: Mutex::new(None),
        }
    }

    pub(super) fn browser_allowed(&self, principal: &BrowserPrincipal) -> Result<(), Fault> {
        let Some(username) = principal.username().filter(|name| linux_username(name)) else {
            return Err(Fault::Forbidden);
        };
        if principal.issuer() != self.config.issuer {
            return Err(Fault::Forbidden);
        }
        self.accounts(&json!({"op":"get","username":username}))
            .map(|_| ())
            .map_err(|fault| {
                if fault == Fault::Missing {
                    Fault::Forbidden
                } else {
                    fault
                }
            })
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
        if keys.is_none() {
            let edit = store.files.try_edit().map_err(|_| Fault::Unavailable)?;
            *keys = Some(KeyRoster::decode(
                edit.read_access_keys(LIMIT).map_err(|_| Fault::Storage)?,
            )?);
        }
        use_keys(keys.as_ref().ok_or(Fault::Storage)?)
    }

    fn change_keys<T>(
        &self,
        store: &ManagedStore,
        change: impl FnOnce(&mut KeyRoster) -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        let mut cached = self.keys.lock().map_err(|_| Fault::Storage)?;
        let edit = store.files.try_edit().map_err(|_| Fault::Unavailable)?;
        store.check_writer(&edit, None)?;
        let mut roster =
            KeyRoster::decode(edit.read_access_keys(LIMIT).map_err(|_| Fault::Storage)?)?;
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
        let value = rptadv_json::decode_value(&reply).map_err(|_| Fault::Unavailable)?;
        match value.get("error").and_then(Value::as_str) {
            Some("missing") => Err(Fault::Missing),
            Some("protected") => Err(Fault::Forbidden),
            Some("exists") => Err(Fault::Conflict),
            Some("invalid") => Err(Fault::Invalid),
            Some(_) => Err(Fault::Unavailable),
            None => value.get("result").cloned().ok_or(Fault::Unavailable),
        }
    }

    pub(super) fn request(
        &self,
        api: &Api,
        store: &ManagedStore,
        request: &AdmittedRequest,
        route: &Route,
        params: Parameters<'_>,
    ) -> Result<Response<Vec<u8>>, Fault> {
        if !route.methods.contains(&request.method.as_str()) {
            return Err(Fault::Method);
        }
        if request.target.query().is_some() {
            return Err(Fault::Malformed);
        }
        match route.target {
            Target::AccessUsers | Target::AccessUser => {
                self.users(api, request, route, params.name)
            }
            Target::ApiKeys | Target::ApiKey => {
                self.keys(api, store, request, route, params.request)
            }
            _ => Err(Fault::Missing),
        }
    }

    fn users(
        &self,
        api: &Api,
        request: &AdmittedRequest,
        route: &Route,
        username: Option<&str>,
    ) -> Result<Response<Vec<u8>>, Fault> {
        if request.method == Method::GET && username.is_none() {
            let rows: Vec<User> = serde_json::from_value(self.accounts(&json!({"op":"list"}))?)
                .map_err(|_| Fault::Unavailable)?;
            let items = rows
                .iter()
                .map(|row| row.public(api))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(success(
                collection(api, USER_ROOT, &route.profile, items),
                route,
                false,
            ));
        }
        let body = matches!(request.method, Method::POST | Method::PUT | Method::PATCH)
            .then(|| rptadv_json::decode_value(request.body.as_bytes()).map_err(|_| Fault::Invalid))
            .transpose()?;
        let name = username
            .or_else(|| body.as_ref().and_then(|value| value["username"].as_str()))
            .filter(|name| linux_username(name))
            .ok_or(Fault::Invalid)?;
        let operation = match request.method {
            Method::GET => json!({"op":"get","username":name}),
            Method::DELETE => json!({"op":"delete","username":name}),
            Method::POST | Method::PUT => {
                let body = body.as_ref().ok_or(Fault::Invalid)?;
                let create = request.method == Method::POST;
                if !body
                    .as_object()
                    .is_some_and(|fields| fields.len() == if create { 2 } else { 1 })
                {
                    return Err(Fault::Invalid);
                }
                let pass = password(&body["password"]).ok_or(Fault::Invalid)?;
                json!({"op":if create {"create"} else {"password"},"username":name,"password":pass})
            }
            Method::PATCH => {
                let ops = body
                    .as_ref()
                    .and_then(Value::as_array)
                    .filter(|ops| ops.len() == 1)
                    .ok_or(Fault::Invalid)?;
                let op = &ops[0];
                if !matches!(op["op"].as_str(), Some("add" | "replace"))
                    || op["path"] != "/password"
                    || !op.as_object().is_some_and(|fields| fields.len() == 3)
                {
                    return Err(Fault::Invalid);
                }
                let pass = password(&op["value"]).ok_or(Fault::Invalid)?;
                json!({"op":"password","username":name,"password":pass})
            }
            _ => return Err(Fault::Method),
        };
        let reply = self.accounts(&operation)?;
        if request.method == Method::DELETE {
            return Ok(no_content());
        }
        let user: User = serde_json::from_value(reply).map_err(|_| Fault::Unavailable)?;
        Ok(success(
            user.public(api)?,
            route,
            request.method == Method::POST,
        ))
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
                if !value.as_object().is_some_and(|fields| fields.len() == 1) {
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
mod tests {
    use super::*;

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
}

//! HTTP presentations and checked access to the installed controller provider.
use rptadv_controller_routes::{
    Fault,
    resource::ResourceKind as Kind,
    routes::{Route, Target, lookup},
    schema::{Description, media},
};
use rptadv_peer_support::{
    https::{
        OperationIndex, OperationView, PathAndQuery, PublicRead, ReadBody, Response, RootAccess,
        StatusCode,
    },
    working_files::immutable::artifact_sha256,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    sync::{Arc, Mutex, OnceLock},
};

#[allow(warnings, missing_docs, clippy::all)]
mod abi {
    include!(concat!(env!("OUT_DIR"), "/abi.rs"));
}

mod stage;
pub mod status;
#[cfg(feature = "authoring")]
pub use stage::Mode;
pub use stage::describe;

#[cfg(test)]
mod tests;

// Keep one public route table per listener process. Never retain resource bodies,
// revisions, credentials or the identity of the requesting client.
struct Inventory {
    key: Value,
    selection: Description,
    routes: BTreeMap<String, Route>,
    document: OnceLock<Result<Value, Fault>>,
}

impl Inventory {
    fn select(cache: &Mutex<Option<Arc<Self>>>, key: Value) -> Result<Arc<Self>, StatusCode> {
        let mut slot = cache.lock().expect("route inventory");
        if let Some(current) = slot.as_ref().filter(|entry| entry.key == key) {
            return Ok(Arc::clone(current));
        }
        let selection: Description =
            serde_json::from_value(key.clone()).map_err(|_| StatusCode::BAD_GATEWAY)?;
        let entry = Arc::new(Self {
            routes: selection.routes(),
            selection,
            key,
            document: OnceLock::new(),
        });
        *slot = Some(Arc::clone(&entry));
        Ok(entry)
    }

    fn document(&self) -> Result<&Value, StatusCode> {
        self.document
            .get_or_init(|| describe(&self.selection))
            .as_ref()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }
}

/// Complete an admitted public read using the original request target. No write can
/// be admitted here. The station already applied resource and property visibility.
pub fn present(target: PathAndQuery, read: PublicRead) -> Result<Response<Vec<u8>>, StatusCode> {
    let invalid = StatusCode::BAD_GATEWAY;
    static ACTIVE: Mutex<Option<Arc<Inventory>>> = Mutex::new(None);
    let inventory = Inventory::select(&ACTIVE, read.inventory)?;
    let (route, params) =
        lookup(&inventory.selection.mount, &inventory.routes, target.path()).ok_or(invalid)?;
    let discovery;
    let projection = (route.target, read.body);
    let body = match projection {
        (Target::Navigation, ReadBody::Root(browser)) if route.path == "/" => {
            discovery = root(
                &inventory.selection.mount,
                &inventory.routes,
                route,
                browser.as_ref(),
            );
            &discovery
        }
        (_, ReadBody::Root(_)) => return Err(invalid),
        (Target::OpenApi, ReadBody::OpenApi) => inventory.document()?,
        (Target::OpenApi, _) | (_, ReadBody::OpenApi) => return Err(invalid),
        (Target::Operations, ReadBody::Operations(ref index)) => {
            discovery = operations(&inventory.selection.mount, index);
            &discovery
        }
        (Target::Operation, ReadBody::Operation(ref detail))
            if params.boot == Some(detail.boot.into())
                && params.request == Some(detail.request.into()) =>
        {
            discovery = operation(&inventory.selection.mount, detail);
            &discovery
        }
        (_, ReadBody::Operations(_) | ReadBody::Operation(_)) => return Err(invalid),
        (_, ReadBody::Status(read)) => {
            return status::response(&inventory.selection.mount, route, read);
        }
        (_, ReadBody::Resource(ref value)) => value,
    };
    Ok(render(
        target.as_str(),
        &read.revision,
        body,
        route,
        media(route),
    ))
}

pub fn validated_response(
    target: &str,
    revision: &str,
    body: Value,
    route: &Route,
    media: &'static str,
) -> Response<Vec<u8>> {
    render(target, revision, &body, route, media)
}

fn render(
    target: &str,
    revision: &str,
    body: &Value,
    route: &Route,
    media: &'static str,
) -> Response<Vec<u8>> {
    let tag = validator(target, revision, body);
    let mut reply = json_response(StatusCode::OK, body, Some(route), media);
    reply
        .headers_mut()
        .insert("etag", tag.parse().expect("digest validator"));
    reply
}

pub fn response(
    status: StatusCode,
    body: Value,
    r: Option<&Route>,
    media: &'static str,
) -> Response<Vec<u8>> {
    json_response(status, &body, r, media)
}

pub fn json_response(
    status: StatusCode,
    body: &impl serde::Serialize,
    r: Option<&Route>,
    media: &'static str,
) -> Response<Vec<u8>> {
    let mut reply = Response::new(serde_json::to_vec(body).expect("serializable HAL JSON"));
    *reply.status_mut() = status;
    let headers = reply.headers_mut();
    headers.insert("content-type", media.parse().expect("known media"));
    headers.insert("cache-control", "no-store".parse().expect("cache policy"));
    if let Some(r) = r {
        headers.insert(
            "allow",
            r.methods.join(", ").parse().expect("known methods"),
        );
        if r.methods.contains(&"PATCH") {
            headers.insert(
                "accept-patch",
                "application/json-patch+json".parse().expect("patch media"),
            );
        }
    }
    reply
}
pub fn validator(target: &str, revision: &str, body: &Value) -> String {
    // Length-prefix arbitrary path, revision and representation for unambiguous digest input.
    let bytes = serde_json::to_vec(&(target, revision, body)).expect("public validator input");
    let mut tag = String::with_capacity(66);
    tag.push('"');
    for byte in artifact_sha256(&bytes) {
        write!(tag, "{byte:02x}").expect("string write");
    }
    tag.push('"');
    tag
}

/// Link relative to the station-selected API mount.
pub fn href(mount: &str, path: &str) -> Value {
    json!({"href":format!("{mount}{path}")})
}

/// Common HAL links shared by discovery, projections and operation responses.
pub fn links(mount: &str, path: &str, profile: &str) -> Value {
    json!({"self":href(mount,path),"profile":href(mount,&format!("/profiles/{profile}/")),
            "curies":[{"name":"rpt","href":format!("{}/rels/{{rel}}/",mount),"templated":true}]})
}

/// Retain the station's order when generating navigation across boots.
pub fn operations(mount: &str, index: &OperationIndex) -> Value {
    let mut links = links(mount, "/operations/", "operations");
    links["up"] = href(mount, "/");
    links["item"] = Value::Array(
        index
            .items
            .iter()
            .map(|(b, r)| href(mount, &format!("/operations/{b}/{r}/")))
            .collect(),
    );
    links["rpt:request"] =
        json!({"href":format!("{mount}/operations/{}/{{request}}/",index.boot),"templated":true});
    json!({"_links":links,"boot_id":index.boot})
}

/// Use the same representation for an inline reply and a projected GET.
pub fn operation(mount: &str, record: &OperationView) -> Value {
    let path = format!("/operations/{}/{}/", record.boot, record.request);
    let mut links = links(mount, &path, "operation");
    links["up"] = href(mount, "/operations/");
    let outcomes = record
        .outcomes
        .iter()
        .map(|item| {
            let mut row = json!({"target":item.target,"outcome":item.outcome});
            if let Some(query) = &item.result {
                row["result"] = query.clone();
            }
            row
        })
        .collect::<Vec<_>>();
    json!({"_links":links,"configuration":record.configuration,"meta":{"request_version":record.version},"receipt":{"state":record.state,"outcomes":outcomes}})
}

/// Derive the root for each admitted caller, without retaining permissions in inventory.
pub fn root(
    mount: &str,
    routes: &BTreeMap<String, Route>,
    route: &Route,
    browser: Option<&RootAccess>,
) -> Value {
    let mut links = links(
        mount,
        "/",
        &rptadv_controller_routes::schema::name(route, false),
    );
    for (rel, path) in [
        ("rpt:site", "/configuration/site/"),
        ("rpt:ports", "/configuration/ports/"),
        ("rpt:configuration", "/configuration/"),
        ("rpt:effective", "/effective/"),
        ("rpt:status", "/status/"),
        ("rpt:operations", "/operations/"),
        ("rpt:speech-voices", "/speech/voices/"),
        ("rpt:rig-control-options", "/rig-control/options/"),
        ("rpt:changes", "/changes/"),
        ("rpt:health", "/health/"),
        ("describedby", "/openapi.json"),
        ("help", "/docs"),
    ] {
        links[rel] = href(mount, path);
    }
    for (rel, path) in [
        (
            "rpt:recorded-announcements",
            "/voice-messaging/announcements/",
        ),
        ("rpt:voice-messaging", "/voice-messaging/sessions/"),
        ("rpt:access-users", "/access/users/"),
        ("rpt:access-roles", "/access/roles/"),
        ("rpt:access-role-groups", "/access/role-groups/"),
        ("rpt:api-keys", "/access/api-keys/"),
        ("rpt:commissioning", "/commissioning/"),
    ] {
        if routes.contains_key(path) {
            links[rel] = href(mount, path);
        }
    }

    let mut body = json!({"_links":links});
    if let Some(browser) = browser {
        if !browser.commissioning {
            body["_links"]
                .as_object_mut()
                .expect("root HAL links")
                .remove("rpt:commissioning");
        }
        body["permissions"] = browser.permissions.clone();
        if !browser.accounts {
            let links = body["_links"].as_object_mut().expect("root HAL links");
            for relation in [
                "rpt:access-users",
                "rpt:access-roles",
                "rpt:access-role-groups",
                "rpt:api-keys",
            ] {
                links.remove(relation);
            }
        }
    }

    body
}

/// A relation must be in the station's route table or its public alias list.
pub fn relation(routes: &BTreeMap<String, Route>, name: Option<&str>) -> Result<Value, Fault> {
    let name = name.ok_or(Fault::Missing)?;
    let registered = routes.values().any(|r| {
        r.relation() == name
            || matches!(
                (name, r.target),
                ("close", Target::WebRtcSession)
                    | ("allstarlink-codecs", Target::Section(Kind::Allstarlink))
                    | ("recorded-announcements", Target::VoiceAnnouncements)
                    | ("voice-messaging", Target::VoiceSessions)
            )
    });
    if !registered
        && ![
            "start-macro",
            "status-all-ports",
            "lease",
            "end-macro",
            "warning-macro",
            "site",
            "ports",
            "status",
            "operations",
            "configuration",
            "effective",
            "changes",
            "health",
            "sections",
            "protocols",
            "collections",
            "credentials",
            "schema",
            "source",
            "desired",
            "request",
            "speech-voices",
            "access-users",
            "access-roles",
            "access-role-groups",
            "api-keys",
        ]
        .contains(&name)
    {
        return Err(Fault::Missing);
    }
    Ok(json!({"relation":name}))
}

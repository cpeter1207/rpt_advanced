//! HAL documents derived from the same inventory as dispatch and description.
use super::{Fault, Snapshot};
use rpt_advanced_core::{
    config::resources::candidate::{
        ResourceBinding as Binding, ResourceId as Id, ResourceKind as Kind, ResourceScope as Scope,
    },
    management::routes::{self, Parameters, Route, Target, View},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) struct Api {
    pub mount: String,
    pub routes: BTreeMap<String, Route>,
    openapi: Value,
}

pub(super) fn binding_id(s: &Snapshot, r: &Route, p: Parameters<'_>) -> Option<Id> {
    let scope = p
        .port
        .map_or(Scope::Site(s.registry.site_id()), Scope::Port);
    match r.target {
        Target::Metadata => Some(p.port.unwrap_or(s.registry.site_id())),
        Target::Member(_) => p.member,
        Target::Section(k) | Target::Credentials(k) => {
            if k.is_named() {
                p.member
            } else {
                s.registry.binding(scope, k).map(|b| b.id)
            }
        }
        _ => None,
    }
}

#[cfg(test)]
impl Api {
    pub fn new(mount: &str) -> Result<Self, Fault> {
        Self::with_webrtc(mount, false)
    }

    pub fn with_webrtc(mount: &str, available: bool) -> Result<Self, Fault> {
        Self::with_service_owners(mount, available, false, false, false)
    }

    pub fn with_access_owner(
        mount: &str,
        webrtc: bool,
        preview: bool,
        access: bool,
    ) -> Result<Self, Fault> {
        Self::with_service_owners(mount, webrtc, preview, access, false)
    }
}

impl Api {
    pub(super) fn with_service_owners(
        mount: &str,
        webrtc: bool,
        preview: bool,
        access: bool,
        voice: bool,
    ) -> Result<Self, Fault> {
        if !mount.starts_with('/')
            || mount.split('/').skip(1).any(|s| {
                s.is_empty()
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        {
            return Err(Fault::Invalid);
        }
        let routes = routes::inventory_with_voice(webrtc, preview, access, voice);
        let openapi = super::openapi::document(mount, &routes)?;
        Ok(Self {
            mount: mount.to_owned(),
            routes,
            openapi,
        })
    }

    pub(super) fn with_commissioning(mut self, available: bool) -> Result<Self, Fault> {
        if available {
            self.routes.extend(
                routes::commissioning_routes()
                    .into_iter()
                    .map(|route| (route.path.clone(), route)),
            );
            self.openapi = super::openapi::document(&self.mount, &self.routes)?;
        }
        Ok(self)
    }

    pub fn lookup<'a, 'b>(&'a self, path: &'b str) -> Result<(&'a Route, Parameters<'b>), Fault> {
        let relative = path.strip_prefix(&self.mount).ok_or(Fault::Missing)?;
        if let Some(r) = self.routes.get(relative).filter(|r| !r.path.contains('{')) {
            return Ok((r, Parameters::default()));
        }
        self.routes
            .values()
            .find_map(|r| Some((r, r.match_path(relative)?)))
            .ok_or(Fault::Missing)
    }

    pub(super) fn href(&self, path: &str) -> Value {
        json!({"href":format!("{}{path}",self.mount)})
    }

    fn authoring_href(&self, b: Binding, s: &Snapshot) -> Result<String, Fault> {
        let port = match b.scope {
            Scope::Site(_) => None,
            Scope::Port(id) => Some(id),
        };
        let target = if b.kind == Kind::Metadata {
            Target::Metadata
        } else if b.kind.is_named()
            || (port.is_some()
                && matches!(
                    b.kind,
                    Kind::Allstarlink | Kind::Echolink | Kind::PhonePatch
                ))
        {
            Target::Member(b.kind)
        } else {
            Target::Section(b.kind)
        };
        let member = if b.kind == Kind::EcholinkProxy && port.is_some() {
            Some(
                s.registry
                    .binding(b.scope, Kind::Echolink)
                    .ok_or(Fault::Invalid)?
                    .id,
            )
        } else if matches!(target, Target::Member(_)) {
            Some(b.id)
        } else {
            None
        };
        let route = self
            .routes
            .values()
            .find(|r| {
                r.view == Some(View::Configuration)
                    && r.target == target
                    && r.path.contains("{port}") == port.is_some()
            })
            .ok_or(Fault::Invalid)?;
        Ok(format!(
            "{}{}",
            self.mount,
            expand(
                &route.path,
                Parameters {
                    port,
                    member,
                    ..Default::default()
                }
            )
        ))
    }
    pub fn links(&self, path: &str, profile: &str) -> Value {
        json!({"self":self.href(path),"profile":self.href(&format!("/profiles/{profile}/")),
            "curies":[{"name":"rpt","href":format!("{}/rels/{{rel}}/",self.mount),"templated":true}]})
    }

    fn link_status_views(&self, links: &mut Value, query: &str) {
        use super::status::{SNAPSHOT, STREAM, scoped_view};
        links["rpt:status-snapshot"] = self.href(&scoped_view(SNAPSHOT, query));
        links["rpt:status-stream"] = self.href(&scoped_view(STREAM, query));
    }

    pub fn read(
        &self,
        r: &Route,
        p: Parameters<'_>,
        relative: &str,
        s: Option<&Snapshot>,
        live: &super::Observed,
        page: Option<(usize, usize)>,
    ) -> Result<Value, Fault> {
        let mut links = self.links(relative, &super::schema::name(r, false));
        let mut body = json!({});
        if r.view == Some(View::Configuration)
            && p.port.is_some()
            && r.target == Target::Metadata
            && self
                .routes
                .values()
                .any(|route| route.target == Target::Commissioning)
        {
            links["rpt:commissioning"] = self.href("/commissioning/");
        }
        if r.view == Some(View::Configuration)
            && p.port.is_some()
            && let Target::Section(kind) = r.target
            && self
                .routes
                .values()
                .any(|route| route.target == Target::RadioPreviews(kind))
        {
            links["rpt:preview"] = self.href(&format!("{relative}preview/"));
        }
        match r.target {
            Target::OpenApi => return Ok(self.openapi.clone()),
            Target::Schema | Target::Profile => {
                let name = p.name.ok_or(Fault::Missing)?;
                if r.target == Target::Schema && name == "json-patch" {
                    return Ok(super::schema::patch());
                }
                if r.target == Target::Schema && name.ends_with("-response") {
                    let subject = self
                        .routes
                        .values()
                        .find(|v| super::schema::response_name(v) == name)
                        .ok_or(Fault::Missing)?;
                    return Ok(super::schema::response_document(subject));
                }
                let (profile, create) = if r.target == Target::Schema
                    && let Some(base) = name.strip_suffix("-create")
                {
                    (base, true)
                } else {
                    (name, false)
                };
                let subject = self
                    .routes
                    .values()
                    .find(|v| {
                        (v.profile == profile
                            || (super::schema::has_site_defaults(v)
                                && profile.strip_prefix("site-") == Some(v.profile.as_str())))
                            && (!create || v.methods.contains(&"POST"))
                    })
                    .ok_or(Fault::Missing)?;
                if r.target == Target::Schema {
                    return Ok(super::schema::document(subject, create));
                }
                links["describedby"] = self.href(&format!("/schemas/{name}/"));
                body["profile"] = json!(name);
                if subject.target.is_webrtc() {
                    let response = super::schema::response_name(subject);
                    let request = super::schema::name(subject, subject.methods.contains(&"POST"));
                    links["describedby"] = self.href(&format!("/schemas/{response}/"));
                    links["rpt:request"] = self.href(&format!("/schemas/{request}/"));
                }
                if matches!(
                    subject.target,
                    Target::StatusSnapshot | Target::StatusStream
                ) {
                    body["status_selection"] =
                        super::status::profile(subject.target == Target::StatusStream)?;
                    links["describedby"] = self.href("/schemas/status-snapshot-response/");
                    self.link_status_views(&mut links, "");
                }
            }
            Target::Relation => {
                let name = p.name.ok_or(Fault::Missing)?;
                let registered = self.routes.values().any(|r| {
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
                body["relation"] = json!(name);
            }
            Target::Navigation if r.view.is_none() => {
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
                    links[rel] = self.href(path);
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
                    if self.routes.contains_key(path) {
                        links[rel] = self.href(path);
                    }
                }
            }
            Target::Navigation if r.path == "/status/" && s.is_none() => {
                body["status"] = state(s, live);
                links["up"] = self.href("/");
                for name in ["desired", "active", "last-known-good", "storage", "owners"] {
                    links[format!("rpt:{name}")] = self.href(&format!("/status/{name}/"));
                }
            }
            Target::Docs => {
                body["title"] = json!("Repeater controller management");
                links["describedby"] = self.href("/openapi.json");
            }
            Target::Active => {
                body["active_revision"] = json!(live.active_revision);
                links["up"] = self.href("/status/");
            }
            Target::LastKnownGood => {
                body["last_known_good"] = json!(s.and_then(|s| s.last_good.as_ref()));
                links["up"] = self.href("/status/");
            }
            Target::Owners => {
                body["owners"] = state(s, live)["owners"].clone();
                links["up"] = self.href("/status/");
            }
            Target::Storage => {
                body["secrets_state"] = json!(s.map(|s| s.secrets_state));
                body["storage"] = json!(s.map_or("storage_fault", |s| s.storage));
                body["working_fingerprint"] = json!(s.and_then(|s| s.working.as_ref()));
                links["up"] = self.href("/status/");
            }
            Target::Desired => {
                let snapshot = s.ok_or(Fault::Unavailable)?;
                body["desired_revision"] = json!(snapshot.revision);
                links["up"] = self.href("/status/");
            }
            Target::Health | Target::Changes => {
                body["status"] = state(s, live);
                links["up"] = self.href("/");
            }
            Target::RigControlOptions => {
                body = super::rig_control_options::inventory();
                links["up"] = self.href("/");
                links["describedby"] = self.href("/schemas/rig-control-options-response/");
            }
            Target::Operations => {
                links["up"] = self.href("/");
                links["item"] = json!([]);
            }
            Target::Operation => return Err(Fault::Missing),
            _ => {
                let snapshot = s.ok_or(Fault::Unavailable)?;
                if !p.present(r, &snapshot.registry) {
                    return Err(Fault::Missing);
                }
                let scope = p
                    .port
                    .map_or(Scope::Site(snapshot.registry.site_id()), Scope::Port);
                let binding = binding_id(snapshot, r, p);
                body["meta"] = json!({"configuration_revision":snapshot.revision});
                if let Some(id) = binding {
                    body["id"] = json!(id.to_string());
                    if let Some(version) = snapshot.versions.get(&id) {
                        body["meta"]["resource_version"] = json!(version);
                    }
                    if matches!(r.target, Target::Metadata | Target::Member(_)) {
                        if let Some(key) = snapshot
                            .registry
                            .port_keys()
                            .find_map(|(key, p)| (id == p).then_some(key))
                            .or_else(|| {
                                snapshot
                                    .registry
                                    .members()
                                    .iter()
                                    .find_map(|(b, k)| (b.id == id).then_some(k))
                            })
                        {
                            body["key"] = json!(key.as_str());
                        }
                    }
                    if r.view == Some(View::Effective) {
                        let inherited = snapshot
                            .registry
                            .by_id(id)
                            .is_some_and(|b| b.scope != scope);
                        let local = relative.replacen("/effective/", "/configuration/", 1);
                        let source = if inherited {
                            let tail = local
                                .strip_prefix("/configuration/ports/")
                                .and_then(|v| v.split_once('/'))
                                .map(|(_, v)| v)
                                .ok_or(Fault::Invalid)?;
                            format!("/configuration/site/{tail}")
                        } else {
                            local
                        };
                        links["rpt:source"] = self.href(&source);
                    }
                }
                if r.target == Target::Metadata
                    && let Some(port) = p.port
                {
                    links["rpt:maintenance"] = self.href(&format!("/maintenance/ports/{port}/"));
                }
                if r.path == "/configuration/site/" {
                    links["rpt:allstarlink-codecs"] =
                        self.href("/configuration/site/protocol-defaults/allstarlink/");
                }
                links["rpt:changes"] = self.href("/changes/");
                if r.view == Some(View::Configuration) {
                    links["rpt:effective"] =
                        self.href(&relative.replacen("/configuration/", "/effective/", 1));
                    links["rpt:status"] =
                        self.href(&relative.replacen("/configuration/", "/status/", 1));
                    if matches!(r.target, Target::Credentials(_)) {
                        links
                            .as_object_mut()
                            .expect("links")
                            .remove("rpt:effective");
                        links.as_object_mut().expect("links").remove("rpt:status");
                    }
                }
                if matches!(r.target, Target::Peers | Target::Calls) {
                    let port = p.port.ok_or(Fault::Missing)?;
                    let (offset, limit) = page.unwrap_or((0, 20));
                    let (items, more) = live.domain.page(port, r.target, offset, limit);
                    body["_embedded"] = json!({"item": items});
                    links["canonical"] = self.href(relative);
                    if page.is_some() {
                        links["self"] =
                            self.href(&format!("{relative}?offset={offset}&limit={limit}"));
                    }
                    if more {
                        links["next"] = self.href(&format!(
                            "{relative}?offset={}&limit={limit}",
                            offset.saturating_add(limit)
                        ));
                    }
                    if offset > 0 {
                        links["prev"] = self.href(&format!(
                            "{relative}?offset={}&limit={limit}",
                            offset.saturating_sub(limit)
                        ));
                    }
                } else if let Target::Collection(kind) = r.target {
                    if kind == Kind::Device && r.view == Some(View::Configuration) {
                        let settings = snapshot.views.result.as_ref().ok();
                        body["discovered"] = super::devices::inventory(
                            settings.map(|configuration| &configuration.runtime().devices),
                        );
                    }
                    let ids = routes::members(&snapshot.registry, scope, kind, r.view);
                    let items: Vec<_> = ids
                        .iter()
                        .map(|id| self.href(&format!("{relative}{id}/")))
                        .collect();
                    links["item"] = json!(items);
                    body[if r.view == Some(View::Effective) {
                        "effective"
                    } else {
                        "configuration"
                    }] = json!({"members":ids.iter().map(ToString::to_string).collect::<Vec<_>>()});
                    if let Some((offset, count)) = page {
                        body["_embedded"] = json!({"item":ids.iter().skip(offset).take(count).map(|id|json!({"id":id.to_string(),"_links":{"self":self.href(&format!("{relative}{id}/"))}})).collect::<Vec<_>>()});
                        links["canonical"] = self.href(relative);
                        links["self"] =
                            self.href(&format!("{relative}?offset={offset}&limit={count}"));
                        if offset.saturating_add(count) < ids.len() {
                            links["next"] = self.href(&format!(
                                "{relative}?offset={}&limit={count}",
                                offset + count
                            ));
                        }
                        if offset > 0 {
                            links["prev"] = self.href(&format!(
                                "{relative}?offset={}&limit={count}",
                                offset.saturating_sub(count)
                            ));
                        }
                    }
                } else if r.target == Target::Navigation {
                    if r.path == "/status/" {
                        body["status"] = state(s, live);
                        for name in ["desired", "active", "last-known-good", "storage", "owners"] {
                            links[format!("rpt:{name}")] = self.href(&format!("/status/{name}/"));
                        }
                    }
                } else if matches!(r.target, Target::Credentials(_)) {
                    let id = binding.ok_or(Fault::Missing)?;
                    let values = snapshot.configured.get(&id).ok_or(Fault::Missing)?;
                    body["meta"]["credentials"] = json!(values);
                    body["meta"]["secrets_state"] = json!(snapshot.secrets_state);
                } else if r.view == Some(View::Status) {
                    let mut status = live.domain.fields(scope, binding, r.target);
                    status["active_revision"] = json!(live.active_revision);
                    status["owner_generation"] = json!(p.port.and_then(|id| live.owners.get(&id)));
                    body["status"] = status;
                } else {
                    let projections = &snapshot
                        .views
                        .result
                        .as_ref()
                        .map_err(|_| Fault::Unavailable)?
                        .public;
                    let logical = matches!(r.target, Target::Section(_));
                    let kind = match r.target {
                        Target::Section(k) | Target::Member(k) => k,
                        _ => Kind::Metadata,
                    };
                    let data = match (r.view, binding) {
                        (Some(View::Effective), id) => {
                            match id
                                .and_then(|id| projections.effective(scope, id))
                                .or_else(|| projections.fixed_effective.get(&(scope, kind)))
                            {
                                Some(fields) => fields.clone(),
                                None if logical && kind.has_optional_presence() => json!({}),
                                None => return Err(Fault::Unavailable),
                            }
                        }
                        (Some(View::Configuration), Some(id)) => match projections.local.get(&id) {
                            Some(fields) => Value::Object(fields.clone()),
                            None if logical && !snapshot.versions.contains_key(&id) => {
                                json!({})
                            }
                            _ => return Err(Fault::Unavailable),
                        },
                        // Configuration member routes always have a parsed member ID.
                        (Some(View::Configuration), None) => json!({}),
                        _ => return Err(Fault::Missing),
                    };
                    let member = kind.is_named().then_some(binding).flatten();
                    if let Some(references) = projections.message_links.get(&(scope, kind, member))
                    {
                        links["rpt:messages"] = Value::Array(
                            references
                                .iter()
                                .map(|b| {
                                    self.authoring_href(*b, snapshot)
                                        .map(|href| json!({"href":href}))
                                })
                                .collect::<Result<_, _>>()?,
                        );
                    }
                    if r.view == Some(View::Effective) {
                        let key = (scope, kind, if kind.is_named() { binding } else { None });
                        let mut origins = serde_json::Map::new();
                        let mut hrefs = BTreeMap::new();
                        if let Some(sources) = projections.sources.get(&key) {
                            for (path, src) in sources {
                                let mut href = |b: Binding| -> Result<String, Fault> {
                                    if let std::collections::btree_map::Entry::Vacant(e) =
                                        hrefs.entry(b.id)
                                    {
                                        e.insert(self.authoring_href(b, snapshot)?);
                                    }
                                    Ok(hrefs[&b.id].clone())
                                };
                                use super::projections::Origin;
                                let source = match src {
                                    Origin::Resource(b) => {
                                        json!({"kind":"resource","href":href(*b)?})
                                    }
                                    Origin::Derived(bindings) => {
                                        json!({"kind":"derived","sources":bindings.iter().map(|b|href(*b).map(|v|json!({"href":v}))).collect::<Result<Vec<_>,_>>()?})
                                    }
                                    Origin::BuiltIn => json!({"kind":"built-in"}),
                                };
                                origins.insert(path.clone(), source);
                            }
                        }
                        body["meta"]["sources"] = Value::Object(origins);
                        if matches!(scope, Scope::Site(_))
                            && let Some(fields) = projections.site_diagnostics.get(&kind)
                        {
                            body["meta"]["deferred_relationships"] = json!(fields);
                        }
                    }
                    if kind == Kind::Event {
                        body.as_object_mut()
                            .expect("body")
                            .extend(data.as_object().ok_or(Fault::Invalid)?.clone());
                    } else {
                        body[if r.view == Some(View::Effective) {
                            "effective"
                        } else {
                            "configuration"
                        }] = data;
                    }
                    if let Some(id) = binding
                        && let Some(flags) = snapshot.configured.get(&id)
                    {
                        body["meta"]["credentials"] = json!(flags);
                        body["meta"]["secrets_state"] = json!(snapshot.secrets_state);
                    }
                }
                if let Some(id) = binding
                    && let Ok(projections) = &snapshot.views.result
                    && let Some(event) = projections.public.event_links.get(&(scope, id))
                {
                    if r.view == Some(View::Effective) && !event.timezones.is_empty() {
                        body["meta"]["timezones"] = json!(event.timezones);
                    }
                    let macro_link =
                        |b: &rpt_advanced_core::config::resources::candidate::ResourceBinding| {
                            let scope = match b.scope {
                                Scope::Site(_) => "site".to_owned(),
                                Scope::Port(id) => format!("ports/{id}"),
                            };
                            self.href(&format!("/configuration/{scope}/command/macros/{}/", b.id))
                        };
                    links["rpt:start-macro"] = macro_link(&event.start);
                    if let Some(end) = &event.end {
                        links["rpt:end-macro"] = macro_link(end);
                    }
                    links["rpt:warning-macro"] =
                        Value::Array(event.warnings.iter().map(macro_link).collect());
                }
                self.children(r, p, snapshot, &mut links);
            }
        }
        if r.view == Some(View::Status) {
            if r.path == "/status/" {
                use super::status::{SNAPSHOT, scoped_view};
                self.link_status_views(&mut links, "");
                links["rpt:status-all-ports"] =
                    self.href(&scoped_view(SNAPSHOT, "site=true&all_ports=true"));
            } else if r.target == Target::Metadata {
                let query = p
                    .port
                    .map_or_else(|| "site=true".to_owned(), |port| format!("port={port}"));
                self.link_status_views(&mut links, &query);
                if let Some(port) = p.port
                    && live.status_ready
                    && live.owners.contains_key(&port)
                    && let Some(collection) = self
                        .routes
                        .values()
                        .find(|route| route.target == Target::WebRtcSessions)
                {
                    links["rpt:webrtc-sessions"] = self.href(&expand(&collection.path, p));
                }
            }
        }
        body["_links"] = links;
        Ok(body)
    }

    pub fn parent_link(&self, r: &Route, p: Parameters<'_>) -> Value {
        let parent = r
            .path
            .trim_end_matches('/')
            .rmatch_indices('/')
            .map(|(slash, _)| &r.path[..=slash])
            .find(|path| self.routes.contains_key(*path))
            .unwrap_or("/");
        self.href(&expand(parent, p))
    }

    fn children(&self, r: &Route, p: Parameters<'_>, s: &Snapshot, links: &mut Value) {
        links["up"] = self.parent_link(r, p);
        let mut children = Vec::new();
        for child in self
            .routes
            .values()
            .filter(|v| v.view == r.view && v.path != r.path && v.path.starts_with(&r.path))
        {
            let tail = &child.path[r.path.len()..];
            if tail.contains('{') || !p.present(child, &s.registry) {
                continue;
            }
            let mut parts = tail.trim_end_matches('/').split('/').collect::<Vec<_>>();
            parts.pop();
            let mut intermediate = r.path.clone();
            let indirect = parts.iter().any(|part| {
                intermediate.push_str(part);
                intermediate.push('/');
                self.routes.contains_key(&intermediate)
            });
            if indirect
                && !(r.target == Target::Metadata && matches!(child.target, Target::Collection(_)))
            {
                continue;
            }
            if matches!(child.target, Target::Credentials(_))
                && !binding_id(s, child, p).is_some_and(|id| s.configured.contains_key(&id))
            {
                continue;
            }
            let href = self.href(&expand(&child.path, p));
            links[format!("rpt:{}", child.relation())] = href.clone();
            children.push(href);
        }
        if !children.is_empty() {
            links["rpt:sections"] = Value::Array(children);
        }
    }
}

fn expand(path: &str, p: Parameters<'_>) -> String {
    let mut href = path.to_owned();
    for (name, id) in [("{port}", p.port), ("{member}", p.member)] {
        if let Some(id) = id {
            href = href.replace(name, &id.to_string());
        }
    }
    href
}

fn state(s: Option<&Snapshot>, o: &super::Observed) -> Value {
    json!({"storage":s.map_or("storage_fault",|s|s.storage),"secrets_state":s.map(|s|s.secrets_state),"desired_revision":s.map(|s|&s.revision),
        "last_known_good":s.and_then(|s|s.last_good.as_ref()),"active_revision":o.active_revision,"owners":o.owners.iter().map(|(id,g)|(id.to_string(),json!(g))).collect::<serde_json::Map<_,_>>(),
        "working_fingerprint":s.and_then(|s|s.working.as_ref()),"historical_activation":s.map(|s|s.activation)})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_without_snapshot(api: &Api, path: &str) -> Result<Value, Fault> {
        let target = format!("{}{path}", api.mount);
        let (route, parameters) = api.lookup(&target)?;
        api.read(
            route,
            parameters,
            path,
            None,
            &super::super::Observed::default(),
            None,
        )
    }

    #[test]
    fn public_configuration_reads_keep_empty_sections_and_registered_members_distinct() {
        use super::super::{ManifestRef, Observed, PreparedViews};
        use crate::fixture::station::{LOCAL, SITE, prepare};
        use rpt_advanced_core::config::resources::{PortKey, manifest::ContentHash};
        use std::sync::Arc;

        let prepared = prepare(
            &[(LOCAL, "1000", json!({}))],
            &[(
                SITE,
                Kind::Macro,
                "pause",
                json!({"actions":[{"action":"pause"}]}),
            )],
        );
        let registry = prepared.runtime().registry.clone();
        let site = Scope::Site(registry.site_id());
        let member = registry
            .named_binding(site, Kind::Macro, &PortKey::new("pause"))
            .unwrap();
        let snapshot = Snapshot {
            registry,
            revision: "test-revision".into(),
            last_good: None,
            activation: "confirmed",
            storage: "ready",
            working: None,
            versions: BTreeMap::from([(member.id, "test-version".into())]),
            views: Arc::new(PreparedViews {
                selection: ManifestRef {
                    manifest: "test-manifest".parse().unwrap(),
                    revision: "test-revision".parse().unwrap(),
                    sha256: ContentHash::from_bytes([0; 32]),
                },
                result: Ok(prepared),
                credential_slots: Vec::new(),
            }),
            secrets_state: "ready",
            configured: BTreeMap::new(),
        };
        let api = Api::new("/review/v1").unwrap();
        let read = |path: &str| {
            let path_in_mount = format!("{}{path}", api.mount);
            let (route, parameters) = api.lookup(&path_in_mount)?;
            api.read(
                route,
                parameters,
                path,
                Some(&snapshot),
                &Observed::default(),
                None,
            )
        };

        let empty = read("/configuration/site/radio/").unwrap();
        assert_eq!(empty["configuration"], json!({}));
        assert!(empty.get("id").is_none());

        let site_macro = format!("/configuration/site/command/macros/{}/", member.id);
        let configured = read(&site_macro).unwrap();
        assert_eq!(configured["id"], member.id.to_string());
        assert_eq!(
            configured["configuration"]["actions"],
            json!([{"action":"pause"}]),
        );

        let port_macro = format!("/configuration/ports/{LOCAL}/command/macros/{}/", member.id);
        assert_eq!(read(&port_macro), Err(Fault::Missing));
        let effective_macro = port_macro.replacen("/configuration/", "/effective/", 1);
        let inherited = read(&effective_macro).unwrap();
        assert_eq!(inherited["id"], member.id.to_string());
        assert_eq!(
            inherited["effective"]["actions"],
            configured["configuration"]["actions"],
        );
        assert_eq!(
            inherited["_links"]["rpt:source"]["href"],
            format!("{}{site_macro}", api.mount)
        );
    }

    #[test]
    fn management_mount_accepts_only_complete_static_path_segments() {
        for invalid in ["v1", "/", "/review//v1", "/review/v1/", "/review/v 1"] {
            assert!(
                matches!(Api::new(invalid), Err(Fault::Invalid)),
                "{invalid}"
            );
        }
        let api = Api::new("/station-settings/v1_2").unwrap();
        let root = read_without_snapshot(&api, "/").unwrap();
        assert_eq!(root["_links"]["self"]["href"], "/station-settings/v1_2/");
        assert!(root["_links"].get("up").is_none());
        assert_eq!(
            root["_links"]["rpt:status"]["href"],
            "/station-settings/v1_2/status/"
        );
    }

    #[test]
    fn configuration_links_use_the_nearest_registered_parent() {
        let api = Api::new("/review/v1").unwrap();
        let port = "/configuration/ports/3e492339-a018-49fd-8643-7e257cbbbad0/";
        for (child, parent) in [
            ("/configuration/".to_owned(), "/"),
            (port.to_owned(), "/configuration/ports/"),
            (format!("{port}rx/audio/"), port),
        ] {
            let path = format!("{}{child}", api.mount);
            let (route, parameters) = api.lookup(&path).unwrap();
            assert_eq!(api.parent_link(route, parameters), api.href(parent));
        }
    }

    #[test]
    fn relation_discovery_rejects_unknown_relations_and_preserves_registered_aliases() {
        let api = Api::with_webrtc("/review/v1", true).unwrap();
        for relation in ["status", "warning-macro", "close"] {
            let definition = read_without_snapshot(&api, &format!("/rels/{relation}/")).unwrap();
            assert_eq!(definition["relation"], relation);
        }
        assert!(matches!(
            read_without_snapshot(&api, "/rels/not-a-controller-relation/"),
            Err(Fault::Missing)
        ));
    }

    #[test]
    fn read_only_operation_representation_cannot_fabricate_a_live_receipt() {
        let api = Api::new("/review/v1").unwrap();
        let operations = read_without_snapshot(&api, "/operations/").unwrap();
        assert_eq!(operations["_links"]["up"]["href"], "/review/v1/");
        assert_eq!(operations["_links"]["item"], json!([]));
        let boot = "ef799025-03dd-4540-b13a-dc1bc64e93c5";
        let request = "f7000000-0000-4000-8000-000000000002";
        assert!(matches!(
            read_without_snapshot(&api, &format!("/operations/{boot}/{request}/")),
            Err(Fault::Missing)
        ));
    }

    #[test]
    fn incomplete_public_projection_reports_unavailable_without_hiding_a_valid_selection() {
        use super::super::{
            Admission, Graph, Observed, PreparedConfiguration, PreparedViews, ProfileInputs,
            StatusCode, Transaction, fresh,
        };
        use crate::configuration_transaction::tests::with_confirmed_management_store;
        use std::sync::Arc;

        with_confirmed_management_store(|store| {
            let guard = store.files.try_edit().unwrap();
            let tx = Transaction::new(&guard, store.limits);
            let base = tx.inspect().unwrap();
            let scope = Scope::Site(base.desired.manifest().registry().site_id());
            let mut graph = Graph::selected(&base.desired);
            let binding = graph.ensure_section(scope, Kind::Radio).unwrap();
            let fields = json!({"duplex_mode":"full"});
            graph
                .replace(binding, fields.as_object().unwrap().clone())
                .unwrap();
            tx.commit(
                Admission::Save { state: base.digest },
                &tx.inventory().unwrap(),
                &graph.manifest(fresh().unwrap()).unwrap(),
                &graph.changed(),
                fresh().unwrap(),
            )
            .unwrap();
            tx.reconcile().unwrap();
            let selected = tx.inspect().unwrap();
            let candidate = selected.desired.assemble_candidate().unwrap();
            let prepared =
                PreparedConfiguration::prepare(&candidate, None, &ProfileInputs::installed())
                    .unwrap();
            let mut snapshot = Snapshot::from_selected(
                &selected,
                Arc::new(PreparedViews {
                    selection: selected.state.desired.clone(),
                    result: Ok(prepared),
                    credential_slots: Vec::new(),
                }),
            );
            let api = Api::with_service_owners("/review/v1", false, false, true, true).unwrap();
            let read = |snapshot: &Snapshot, path: &str| {
                let target = format!("{}{path}", api.mount);
                let (route, parameters) = api.lookup(&target)?;
                api.read(
                    route,
                    parameters,
                    path,
                    Some(snapshot),
                    &Observed::default(),
                    None,
                )
            };
            let configured = "/configuration/site/radio/";
            let effective = "/effective/site/radio/";
            let before = read(&snapshot, configured).unwrap();
            assert_eq!(before["configuration"], fields);
            assert!(before["meta"]["resource_version"].is_string());
            assert_eq!(
                read(&snapshot, effective).unwrap()["effective"]["duplex_mode"],
                "full"
            );

            // Voice sessions have their own worker and cannot be rendered from configuration.
            let sessions = "/voice-messaging/sessions/";
            assert_eq!(api.routes[sessions].target, Target::VoiceSessions);
            let fault = read(&snapshot, sessions).unwrap_err();
            assert_eq!(fault, Fault::Missing);
            assert_eq!(fault.wire(), (StatusCode::NOT_FOUND, "not_found"));

            // Withhold the renderer's entries in this in-memory view. The registry
            // and selected immutable objects still come from the verified store.
            let projections = &mut Arc::get_mut(&mut snapshot.views)
                .unwrap()
                .result
                .as_mut()
                .unwrap()
                .public;
            assert!(projections.local.remove(&binding.id).is_some());
            assert!(
                projections
                    .fixed_effective
                    .remove(&(scope, Kind::Radio))
                    .is_some()
            );

            for path in [configured, effective] {
                let fault = read(&snapshot, path).unwrap_err();
                assert_eq!(fault, Fault::Unavailable);
                assert_eq!(
                    fault.wire(),
                    (StatusCode::SERVICE_UNAVAILABLE, "unavailable")
                );
            }
            let optional = "/effective/site/protocol-defaults/phone-patch/";
            assert_eq!(read(&snapshot, optional).unwrap()["effective"], json!({}));
            let desired = read(&snapshot, "/status/desired/").unwrap();
            assert_eq!(desired["desired_revision"], snapshot.revision);
            let unchanged = tx.inspect().unwrap();
            assert_eq!(unchanged.digest, selected.digest);
            assert_eq!(unchanged.observed_working, selected.observed_working);
        });
    }

    #[test]
    fn recovery_status_keeps_owner_and_revision_links_before_a_store_is_readable() {
        let api = Api::new("/review/v1").unwrap();
        let status = read_without_snapshot(&api, "/status/").unwrap();
        assert_eq!(status["status"]["storage"], "storage_fault");
        assert_eq!(status["_links"]["up"]["href"], "/review/v1/");
        for (relation, field, expected) in [
            ("active", "active_revision", Value::Null),
            ("last-known-good", "last_known_good", Value::Null),
            ("owners", "owners", json!({})),
            ("storage", "storage", json!("storage_fault")),
        ] {
            let path = format!("/status/{relation}/");
            assert_eq!(
                status["_links"][format!("rpt:{relation}")]["href"],
                format!("/review/v1{path}")
            );
            let leaf = read_without_snapshot(&api, &path).unwrap();
            assert_eq!(leaf[field], expected);
            assert_eq!(leaf["_links"]["up"]["href"], "/review/v1/status/");
        }
        assert_eq!(
            status["_links"]["rpt:desired"]["href"],
            "/review/v1/status/desired/"
        );
        assert!(matches!(
            read_without_snapshot(&api, "/status/desired/"),
            Err(Fault::Unavailable)
        ));
    }

    #[test]
    fn published_voice_and_codec_relation_names_resolve_in_curies() {
        for voice in [false, true] {
            let api = Api::with_service_owners("/review/v1", false, false, false, voice).unwrap();
            let root = read_without_snapshot(&api, "/").unwrap();
            let template = root["_links"]["curies"][0]["href"].as_str().unwrap();
            for (name, available) in [
                ("allstarlink-codecs", true),
                ("recorded-announcements", voice),
                ("voice-messaging", voice),
            ] {
                let target = template.replace("{rel}", name);
                let path = target.strip_prefix(&api.mount).unwrap();
                let reply = read_without_snapshot(&api, path);
                if available {
                    let relation = reply.unwrap();
                    assert_eq!(relation["relation"], name);
                    assert_eq!(relation["_links"]["self"]["href"], target);
                } else {
                    assert!(matches!(reply, Err(Fault::Missing)));
                }
            }
        }
    }

    #[test]
    fn discovery_advertises_only_the_available_voice_and_access_owners() {
        for (voice, access) in [(false, false), (true, false), (false, true), (true, true)] {
            let api = Api::with_service_owners("/review/v1", false, false, access, voice).unwrap();
            let root = read_without_snapshot(&api, "/").unwrap();
            let links = root["_links"].as_object().unwrap();
            for (relation, path, available) in [
                (
                    "rpt:recorded-announcements",
                    "/voice-messaging/announcements/",
                    voice,
                ),
                ("rpt:voice-messaging", "/voice-messaging/sessions/", voice),
                ("rpt:access-users", "/access/users/", access),
                ("rpt:access-roles", "/access/roles/", access),
                ("rpt:access-role-groups", "/access/role-groups/", access),
                ("rpt:api-keys", "/access/api-keys/", access),
            ] {
                let target = format!("/review/v1{path}");
                assert_eq!(api.lookup(&target).is_ok(), available);
                assert_eq!(
                    links.get(relation).and_then(|link| link["href"].as_str()),
                    available.then_some(target.as_str())
                );
            }
        }
    }
}

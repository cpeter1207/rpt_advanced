//! Volatile, acknowledged changes to a saved port section.
use super::*;
use rptadv_peer_support::https::{BrowserPrincipal, canonical_validator};

const LIFETIME: Duration = Duration::from_secs(60);

/// Strip the three physical mixer settings before comparing interface configurations.
fn interface_without_levels(mut configuration: Value) -> Result<Value, Fault> {
    let fields = configuration.as_object_mut().ok_or(Fault::Invalid)?;
    if let Some(audio) = fields.get_mut("audio") {
        let audio = audio.as_object_mut().ok_or(Fault::Invalid)?;
        for key in ["input_gain_db", "output_a_gain_db", "output_b_gain_db"] {
            audio.remove(key);
        }
        if audio.is_empty() {
            fields.remove("audio");
        }
    }
    Ok(configuration)
}

struct Lease {
    session: Id,
    principal: BrowserPrincipal,
    kind: Kind,
    revision: String,
    generation: u64,
    base_etag: String,
    configuration: Value,
    digest: [u8; 32],
    version: Id,
    until: Instant,
}

impl Lease {
    fn etag(&self, path: &str, phase: &str) -> String {
        validator(
            path,
            &self.revision,
            &json!([self.version.to_string(), phase]),
        )
    }

    fn phase(admitted: bool, now: Instant, until: Instant) -> &'static str {
        if admitted && now < until {
            "applied"
        } else {
            "restoring"
        }
    }

    fn is_active(&self, port: Id, live: &Observed) -> bool {
        live.active_revision.as_deref() == Some(self.revision.as_str())
            && live.owners.get(&port) == Some(&self.generation)
    }
}

#[derive(Default)]
pub(super) struct Book(BTreeMap<Id, Lease>);

impl<R: Runtime> Backend<R> {
    /// Both a durable write and expiry run on the same writer as preview updates.
    pub(super) fn clear_radio_previews(&self, expired_only: bool) -> Result<(), Fault> {
        let mut book = self.tuning.lock().expect("radio preview state");
        let live = self.runtime.observed();
        let now = Instant::now();
        let ports = book
            .0
            .iter()
            .filter_map(|(port, row)| (!expired_only || row.until <= now).then_some(*port))
            .collect::<Vec<_>>();
        let mut outcome = Ok(());
        for port in ports {
            match self.restore_radio_preview(port, &book.0[&port], &live) {
                Ok(()) => {
                    book.0.remove(&port);
                }
                Err(fault) => outcome = Err(fault),
            }
        }
        outcome
    }

    fn restore_radio_preview(&self, port: Id, row: &Lease, live: &Observed) -> Result<(), Fault> {
        if row.is_active(port, live) {
            self.runtime
                .apply_radio_preview(port, &row.revision, row.generation, None)?;
        }
        Ok(())
    }

    pub(super) fn radio_preview(
        &self,
        req: &AdmittedRequest,
        route: &Route,
        parameters: Parameters<'_>,
    ) -> Result<Response<Vec<u8>>, Fault> {
        let principal = req.browser_principal().ok_or(Fault::Forbidden)?;
        let port = parameters.port.ok_or(Fault::Missing)?;
        let path = req.target.path();
        let relative = path.strip_prefix(&self.api.mount).ok_or(Fault::Missing)?;
        let mut links = self.api.links(relative, &route.profile);
        let live = self.runtime.observed();
        let present = self
            .cached
            .read()
            .expect("management snapshot")
            .as_ref()
            .is_some_and(|snapshot| parameters.present(route, &snapshot.registry));
        if !present {
            return Err(Fault::Missing);
        }
        let Target::RadioPreview(kind) = route.target else {
            let parent = relative.strip_suffix("preview/").ok_or(Fault::Missing)?;
            links["up"] = self.api.href(parent);
            links["rpt:member"] = json!({
                "href":format!("{}{relative}{{request}}/", self.api.mount),
                "templated":true,
            });
            return Ok(response(
                StatusCode::OK,
                json!({"_links": links}),
                Some(route),
                "application/hal+json",
            ));
        };

        let session = parameters.request.ok_or(Fault::Missing)?;
        let collection = relative
            .strip_suffix(&format!("{session}/"))
            .ok_or(Fault::Missing)?;
        links["up"] = self.api.href(collection);
        let mut book = if req.method == Method::GET {
            self.tuning.try_lock().map_err(|_| Fault::Unavailable)?
        } else {
            self.tuning.lock().expect("radio preview state")
        };
        let stored = book.0.get(&port);
        let prior = stored.filter(|row| {
            row.session == session && row.kind == kind && &row.principal == principal
        });
        if req.method == Method::GET {
            let row = prior.ok_or(Fault::Missing)?;
            if !row.is_active(port, &live) {
                return Err(Fault::Gone);
            }
            let phase = Lease::phase(
                self.runtime.permits_save(&row.revision),
                Instant::now(),
                row.until,
            );
            return Ok(preview_reply(
                StatusCode::OK,
                route,
                path,
                links,
                row,
                phase,
            ));
        }
        if stored.is_some() && prior.is_none() {
            return Err(Fault::Conflict);
        }
        if let Some(row) = prior {
            if !row.is_active(port, &live) {
                book.0.remove(&port);
                return Err(Fault::Gone);
            }
            if req.headers.contains_key("if-none-match") {
                return Err(Fault::PreconditionFailed);
            }
            let phase = Lease::phase(
                self.runtime.permits_save(&row.revision),
                Instant::now(),
                row.until,
            );
            require(&req.headers, &row.etag(path, phase))?;
            if req.method == Method::DELETE {
                self.restore_radio_preview(port, row, &live)?;
                book.0.remove(&port);
                return Ok(Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Vec::new())
                    .expect("empty response"));
            }
            if phase == "restoring" {
                return Err(Fault::Gone);
            }
        } else {
            if req.method != Method::PUT {
                return Err(Fault::Missing);
            }
            if req.headers.contains_key("if-match") {
                return Err(Fault::PreconditionFailed);
            }
            match req.headers.get("if-none-match") {
                Some(value) if value.as_bytes() == b"*" => {}
                Some(_) => return Err(Fault::PreconditionFailed),
                None => return Err(Fault::PreconditionRequired),
            }
        }
        let base_etag;
        let config;
        if req.method == Method::PUT {
            let input =
                rptadv_json::decode_value(req.body.as_bytes()).map_err(|_| Fault::Malformed)?;
            base_etag = canonical_validator(
                input
                    .get("base_etag")
                    .and_then(Value::as_str)
                    .ok_or(Fault::Invalid)?,
            )
            .into_owned();
            config = input
                .get("configuration")
                .filter(|value| value.is_object())
                .ok_or(Fault::Invalid)?
                .clone();
        } else {
            let row = prior.ok_or(Fault::Missing)?;
            base_etag = row.base_etag.clone();
            let edit = authoring::stage(
                &Method::PATCH,
                Target::Section(kind),
                kind,
                json!({"configuration": row.configuration}),
                req.body.as_bytes(),
            )?;
            config = Value::Object(edit.fields);
        }
        let digest = artifact_sha256(&serde_json::to_vec(&config).map_err(|_| Fault::Malformed)?);
        let generation = *live.owners.get(&port).ok_or(Fault::Conflict)?;
        let revision = live.active_revision.as_deref().ok_or(Fault::Conflict)?;
        if let Some(row) = prior {
            if row.base_etag != base_etag {
                return Err(Fault::PreconditionFailed);
            }
            if row.digest == digest {
                let row = book.0.get_mut(&port).expect("same preview owner");
                row.until = Instant::now() + LIFETIME;
                return Ok(preview_reply(
                    StatusCode::OK,
                    route,
                    path,
                    links,
                    row,
                    "applied",
                ));
            }
        }
        let section = collection
            .strip_suffix("preview/")
            .ok_or(Fault::Malformed)?;
        let (compiled, normalized) =
            self.prepare_radio_preview(port, kind, section, &base_etag, &config, &live)?;
        let status = if prior.is_some() {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        };
        let version = fresh()?;
        self.runtime
            .apply_radio_preview(port, revision, generation, Some(&compiled))?;
        let row = Lease {
            session,
            principal: principal.clone(),
            kind,
            revision: revision.to_owned(),
            generation,
            base_etag,
            configuration: normalized,
            digest,
            version,
            until: Instant::now() + LIFETIME,
        };
        let reply = preview_reply(status, route, path, links, &row, "applied");
        book.0.insert(port, row);
        Ok(reply)
    }

    fn prepare_radio_preview(
        &self,
        port: Id,
        kind: Kind,
        relative: &str,
        base_etag: &str,
        draft: &Value,
        live: &Observed,
    ) -> Result<(PreparedConfiguration, Value), Fault> {
        let path = format!("{}{relative}", self.api.mount);
        let (section, parameters) = self.api.lookup(&path)?;
        if section.target != Target::Section(kind) {
            return Err(Fault::Missing);
        }
        let guard = self.store.files.try_edit().map_err(lock_error)?;
        let selected = Transaction::new(&guard, self.store.limits).inspect()?;
        let saved = self.snapshot(&selected, None)?;
        if saved.storage != "ready"
            || live.active_revision.as_deref() != Some(saved.revision.as_str())
            || !self.runtime.permits_save(&saved.revision)
        {
            return Err(Fault::Conflict);
        }
        let body = self
            .api
            .read(section, parameters, relative, Some(&saved), live, None)?;
        if validator(&path, &saved.revision, &body) != base_etag {
            return Err(Fault::PreconditionFailed);
        }
        if kind == Kind::Interface
            && interface_without_levels(draft.clone())?
                != interface_without_levels(body["configuration"].clone())?
        {
            return Err(Fault::Invalid);
        }
        let mut graph = Graph::selected(&selected.desired);
        let binding = graph.ensure_section(Scope::Port(port), kind)?;
        let fields = draft.as_object().ok_or(Fault::Invalid)?.clone();
        graph.replace(binding, fields)?;
        let manifest = graph.manifest(fresh()?)?;
        let candidate = graph.assemble(&manifest)?;
        drop(guard);
        let zone = crate::schedule_zone::capture();
        let compiled = PreparedConfiguration::prepare(&candidate, zone.as_deref(), &self.inputs)?;
        for warning in &compiled.public.warnings {
            self.runtime.diagnostic(*warning);
        }
        let normalized = Value::Object(compiled.public.normalized(binding)?);
        Ok((compiled, normalized))
    }
}

fn preview_reply(
    status: StatusCode,
    route: &Route,
    path: &str,
    links: Value,
    row: &Lease,
    phase: &str,
) -> Response<Vec<u8>> {
    let mut reply = response(
        status,
        json!({
            "phase": phase,
            "configuration": row.configuration,
            "lease_seconds": LIFETIME.as_secs(),
            "_links": links,
        }),
        Some(route),
        "application/hal+json",
    );
    reply.headers_mut().insert(
        "etag",
        row.etag(path, phase).parse().expect("preview validator"),
    );
    reply
}

#[cfg(test)]
#[test]
fn preview_expires_at_its_deadline_even_if_the_port_still_permits_saving() {
    let now = Instant::now();
    let until = now + LIFETIME;
    assert_eq!(Lease::phase(true, now, until), "applied");
    assert_eq!(Lease::phase(false, now, until), "restoring");
    assert_eq!(Lease::phase(true, until, until), "restoring");
    assert_eq!(
        Lease::phase(true, until + Duration::from_millis(1), until),
        "restoring"
    );
}

#[cfg(test)]
#[test]
fn a_preview_cannot_prepare_another_registered_configuration_resource() {
    use crate::configuration_transaction::tests::{
        RuntimeFixture, with_confirmed_management_store,
    };

    with_confirmed_management_store(|store| {
        let runtime = Arc::new(RuntimeFixture::default());
        let app = Coordinator::new(
            store,
            KeyId::new("example").unwrap(),
            "/api/v1",
            Arc::clone(&runtime),
        )
        .unwrap();
        let observed = runtime.observed();
        let target = "/configuration/site/";
        assert_eq!(
            app.api
                .lookup(&format!("/api/v1{target}"))
                .unwrap()
                .0
                .target,
            Target::Metadata,
        );
        assert!(matches!(
            app.backend.prepare_radio_preview(
                fresh().unwrap(),
                Kind::Radio,
                target,
                "irrelevant",
                &json!({}),
                &observed,
            ),
            Err(Fault::Missing)
        ));
    });
}

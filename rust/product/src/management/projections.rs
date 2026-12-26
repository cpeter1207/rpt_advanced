//! Public shape is built exclusively from validated domain settings.
mod radio;
mod sources;
use super::{Diagnostic, Fault, ProfileInputs};
use rpt_advanced_core::config::{
    EchoLinkAnnouncement, EchoLinkSettings, EchoLinkTelemetry, EchoLinkTransport, LinkLookupMethod,
    resources::{
        ScopeParent,
        candidate::{
            ModularCandidate, ResourceBinding as Binding, ResourceId as Id, ResourceKind as Kind,
            ResourceScope as Scope,
        },
        events::{Boundary, Event, Trigger},
        generation::{RuntimeConfiguration, ScopeConfiguration},
        profiles::*,
    },
};
use rpt_advanced_core::schedule::recurrence::Recurrence;
use serde_json::{Map, Value, json};
pub(super) use sources::Origin;
use std::{collections::BTreeMap, sync::Arc};

pub(super) struct EventLinks {
    pub start: Binding,
    pub end: Option<Binding>,
    pub warnings: Vec<Binding>,
    pub timezones: BTreeMap<String, String>,
}
type Fields = Map<String, Value>;
#[derive(Default)]
pub(super) struct Projections {
    pub sources: BTreeMap<(Scope, Kind, Option<Id>), sources::Origins>,
    pub message_links: BTreeMap<(Scope, Kind, Option<Id>), Vec<Binding>>,
    pub site_diagnostics: BTreeMap<Kind, Vec<&'static str>>,
    pub warnings: Vec<Diagnostic>,
    pub local: BTreeMap<Id, Fields>,
    pub event_links: BTreeMap<(Scope, Id), EventLinks>,
    pub fixed_effective: BTreeMap<(Scope, Kind), Value>,
    effective: BTreeMap<(Scope, Id), (Binding, Value)>,
}

fn parent(p: ScopeParent) -> Value {
    match p {
        ScopeParent::BuiltIn => Value::Null,
        ScopeParent::Site => json!("site"),
    }
}

/// Keep the public availability fault and identify the required package locally.
fn required_catalog_error(_: rpt_advanced_core::messages::CatalogError) -> Fault {
    crate::log_error(
        "rpt_advanced: missing or invalid required en-US catalog from rpt-advanced-lang-en-us",
    );
    Fault::Unavailable
}

/// Public views and native configuration obtained from one checked capture and installation.
pub struct PreparedConfiguration {
    pub(super) public: Projections,
    runtime: Arc<RuntimeConfiguration>,
    inputs: Arc<ProfileInputs>,
}
impl PreparedConfiguration {
    /// Value-free normalization diagnostics produced by this checked generation.
    pub(crate) fn diagnostics(&self) -> &[super::Diagnostic] {
        &self.public.warnings
    }

    /// Borrow the installed input snapshot used throughout this candidate's preparation.
    pub fn inputs(&self) -> &Arc<ProfileInputs> {
        &self.inputs
    }
    /// Retain the verified native graph without borrowing captured files or HAL fields.
    pub fn runtime(&self) -> &Arc<RuntimeConfiguration> {
        &self.runtime
    }
    /// Prepare registered owners, compile their relationships and project their public views.
    pub fn prepare(
        candidate: &ModularCandidate<'_>,
        zone: Option<&str>,
        inputs: &Arc<ProfileInputs>,
    ) -> Result<Self, Fault> {
        #[cfg(test)]
        super::FULL_PREPARATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let registry = candidate.registry();
        let mut out = Projections::default();
        let profiles = candidate
            .resolve_protocol_profiles()
            .map_err(|_| Fault::Conflict)?;
        out.warnings.extend(
            profiles
                .warnings()
                .iter()
                .copied()
                .map(Diagnostic::Resource),
        );
        for local in profiles.locals() {
            out.local
                .insert(local.binding.id, local.configuration.clone());
        }
        let devices = candidate.equipment_devices().map_err(|_| Fault::Conflict)?;
        for (binding, fields) in devices.declarations {
            out.set_effective(binding.scope, binding, Value::Object(fields.clone()));
            out.local.insert(binding.id, fields);
        }
        out.warnings
            .extend(devices.warnings.into_iter().map(Diagnostic::Resource));
        let mut radio = candidate
            .resolve_radio_profiles_with_devices(&devices.devices, super::devices::same_device)
            .map_err(|_| Fault::Conflict)?;
        out.warnings.extend(
            radio
                .warnings()
                .iter()
                .chain(radio.site_warnings())
                .copied()
                .map(Diagnostic::Resource),
        );
        for binding in registry.bindings() {
            if let Some(local) = radio.local(binding.id) {
                out.local.insert(binding.id, local.configuration.clone());
            }
        }
        for d in radio.site_diagnostics() {
            out.site_diagnostics
                .entry(d.resource.kind)
                .or_default()
                .push(d.field);
        }
        let mut scopes = BTreeMap::new();
        let site = Scope::Site(registry.site_id());
        for (scope, id) in std::iter::once((site, registry.site_id()))
            .chain(registry.port_keys().map(|(_, p)| (Scope::Port(p), p)))
        {
            let site_meta = candidate.site_metadata();
            let (m, e) = match scope {
                Scope::Site(_) => (site_meta.local(), site_meta.effective()),
                Scope::Port(id) => {
                    let port = candidate.port_metadata(id).ok_or(Fault::Invalid)?;
                    (port.local(), port.effective(site_meta))
                }
            };
            let mut fields = json!({"name":m.name,"inherit_from":parent(m.inherit_from)});
            if let Some(v) = m.enabled {
                fields["enabled"] = json!(v)
            }
            if let Some(v) = &m.callsign {
                fields["callsign"] = json!(v)
            }
            if let Some(v) = &m.language {
                fields["language"] = json!(v)
            }
            let mut effective = json!({
                "name": e.name, "inherit_from": parent(e.inherit_from),
                "enabled": e.enabled, "callsign": e.callsign, "language": e.language,
            });
            if scope == site {
                let multiport = json!(candidate.multiport());
                fields["multiport"] = multiport.clone();
                effective["multiport"] = multiport;
            }
            out.local
                .insert(id, fields.as_object().expect("metadata object").clone());
            let binding = Binding {
                id,
                scope,
                kind: Kind::Metadata,
            };
            out.set_effective(scope, binding, effective);
            radio::scope(&mut out, scope, &radio)?;
            let (asl, echo, phone, proxy) = match scope {
                Scope::Site(_) => {
                    let p = profiles.site_accounts();
                    (
                        &p.allstarlink,
                        &p.echolink,
                        &p.phone_patch,
                        p.echolink_proxy,
                    )
                }
                Scope::Port(id) => {
                    let p = profiles.port(id).ok_or(Fault::Invalid)?;
                    (
                        &p.allstarlink,
                        &p.echolink,
                        &p.phone_patch,
                        p.echolink_proxy,
                    )
                }
            };
            let mut aliases = std::collections::BTreeSet::new();
            if matches!(scope, Scope::Port(_))
                && let Some(n) = asl.as_ref().and_then(|p| p.settings.node_number)
            {
                aliases.insert(n.to_string());
            }
            if matches!(scope, Scope::Port(_))
                && let Some(p) = echo
                && p.settings.node_number != 0
            {
                aliases.insert(rpt_advanced_core::link::EchoAlias::format(
                    p.settings.node_number,
                ));
            }
            let groups = candidate
                .permanent_groups(scope, &aliases)
                .map_err(|_| Fault::Conflict)?;
            out.warnings
                .extend(groups.warnings.iter().copied().map(Diagnostic::Resource));
            out.local.extend(groups.local.clone());
            for (b, g) in groups.effective.values() {
                let mut fields = json!({"remote_node":g.remote_nodes});
                if let Some(name) = &g.group_name {
                    fields["group_name"] = json!(name);
                }
                out.set_effective(scope, *b, fields);
            }
            if let Some(p) = asl {
                let s = &p.settings;
                let mut public = json!({"node_number":s.node_number,"callsign":s.callsign,"allow_nodes":s.allow_nodes,"deny_nodes":s.deny_nodes,
                    "directory_file":s.directory_file,"lookup_method":match s.lookup_method{LinkLookupMethod::Both=>"both",LinkLookupMethod::Dns=>"dns",LinkLookupMethod::File=>"file"},
                    "iax":{"local_port":s.local_port,"codecs":s.codecs,"timing":{"registration_interval_s":s.registration_interval_s}},
                    "status_post":{"timing":{"interval_s":s.status_post_interval_s}}});
                if let Some(contents) = &s.directory_file_contents {
                    public["directory_file_contents"] = Value::from(contents.as_ref());
                }
                public["static_nodes"] = Value::Object(
                    s.static_nodes
                        .iter()
                        .map(|(identity, row)| (identity.clone(), row.public_value()))
                        .collect(),
                );
                if let Some(url) = &s.registration_url {
                    public["iax"]["registration_url"] = json!(url);
                }
                if let Some(url) = &s.status_post_url {
                    public["status_post"]["url"] = json!(url);
                }
                out.protocol(scope, p, public);
            }
            if let Some(p) = phone {
                let s = &p.settings;
                let numbers = |list: &[rpt_advanced_core::link::MailboxId]| {
                    list.iter()
                        .map(|number| number.as_str().to_owned())
                        .collect::<Vec<_>>()
                };
                out.protocol(scope,p,json!({"provider":{"protocol":s.provider.protocol.map(|p|match p{PhoneProtocol::Sip=>"sip",PhoneProtocol::Iax2=>"iax2"}),
                        "server":s.provider.server,"port":s.provider.port,"username":s.provider.username},
                    "playout_destination":match s.playout_destination{PhonePlayoutDestination::Local=>"local",PhonePlayoutDestination::LocalAndLinks=>"local_and_links"},
                    "allow_mailboxes":numbers(&s.allow_mailboxes),"deny_mailboxes":numbers(&s.deny_mailboxes),
                    "isolate_peers":s.isolate_peers,"timing":{"target_latency_ms":s.timing.target_latency_ms,"maximum_latency_ms":s.timing.maximum_latency_ms},
                    "vad":{"enabled":s.vad.enabled,"mode":match s.vad.mode{VadMode::Continuous=>"continuous",VadMode::Kerchunk=>"kerchunk"},"timing":{"hang_ms":s.vad.hang_ms}}}));
            }
            if let Some(p) = echo {
                out.protocol(scope, p, echo_public(&p.settings));
                if proxy.is_some() {
                    out.fixed_effective.insert(
                        (scope, Kind::EcholinkProxy),
                        json!({"host":p.settings.proxy_host,"port":p.settings.proxy_port}),
                    );
                }
            }
            let policy = candidate.command_policy(scope).ok_or(Fault::Invalid)?;
            out.warnings
                .extend(policy.warnings.iter().copied().map(Diagnostic::Resource));
            let mailboxes = candidate
                .mailbox_profiles(scope)
                .map_err(|_| Fault::Conflict)?;
            out.warnings
                .extend(mailboxes.warnings.iter().copied().map(Diagnostic::Resource));
            for mailbox in mailboxes.effective.values() {
                let public = mailbox.public_fields();
                if mailbox.binding.scope == scope {
                    out.local.insert(mailbox.binding.id, public.clone());
                }
                out.set_effective(scope, mailbox.binding, Value::Object(public));
            }
            let mut mappings = Map::new();
            let commands = candidate
                .command_language_with_mappings(scope, |name, fields| {
                    mappings.insert(name.to_owned(), fields.clone());
                })
                .map_err(|_| Fault::Conflict)?;
            {
                let language = &commands.language;
                let limits = &language.limits;
                let mut command_view = json!({"terminator":language.terminator.to_string(),"maximum_digits":language.maximum_digits,"inactivity_timeout_ms":language.inactivity_timeout_ms,
                    "macro_limits":{"max_symbols":limits.max_symbols,"max_actions":limits.max_actions,"max_depth":limits.max_depth,"timing":{"max_duration_ms":limits.max_duration_ms,"pause_ms":limits.pause_ms}},"mappings":mappings});
                command_view
                    .as_object_mut()
                    .expect("command fields")
                    .extend(policy.effective_fields());
                out.fixed_effective
                    .insert((scope, Kind::Command), command_view);
            }
            for key in commands.language.macros.keys() {
                let (binding, _) = commands.named_macro(key).ok_or(Fault::Conflict)?;
                let actions = commands
                    .language
                    .local
                    .iter()
                    .rev()
                    .find_map(|v| v.get("macros")?.get(key)?.get("actions"))
                    .ok_or(Fault::Invalid)?;
                out.set_effective(scope, binding, json!({"actions":actions}));
            }
            for (id, body) in commands.authored() {
                let mut fields = body.clone();
                if let Some(policy_fields) = policy.local(id) {
                    fields.extend(policy_fields.clone());
                }
                out.local.insert(id, fields);
            }
            out.warnings.extend(
                commands
                    .language
                    .warnings
                    .iter()
                    .map(|w| Diagnostic::Command(scope, *w)),
            );
            let language = e.language.parse().map_err(|_| Fault::Invalid)?;
            let installed = inputs
                .messages
                .catalog(&e.language)
                .map_err(required_catalog_error)?;
            let (telemetry, messages, media) = candidate
                .prepare_telemetry(scope, installed, &language)
                .map_err(|_| Fault::Conflict)?;
            let command_recipes = messages
                .command_messages(&commands)
                .map_err(|_| Fault::Conflict)?;
            let station = candidate
                .equipment_profiles(
                    scope,
                    |kind, b| {
                        inputs
                            .interfaces
                            .get(&(kind, b.port, b.property.clone()))
                            .copied()
                            .or_else(|| {
                                crate::site::radio::declared_pin_capability(
                                    radio.port(b.port)?,
                                    b,
                                    kind,
                                )
                            })
                    },
                    &commands,
                    &messages,
                )
                .map_err(|_| Fault::Conflict)?;
            let mut add_recipe =
                |kind, id, recipe: &rpt_advanced_core::composition::Composition| {
                    let links = out.message_links.entry((scope, kind, id)).or_default();
                    for key in recipe.referenced_messages() {
                        if let Some((binding, _)) = messages.effective.get(key)
                            && !links.contains(binding)
                        {
                            links.push(*binding);
                        }
                    }
                };
            let echo_status = if let Some(account) = echo
                && !account.settings.status_message.is_empty()
            {
                let status = messages
                    .compile_text_only(&account.settings.status_message)
                    .map_err(|_| Fault::Conflict)?;
                add_recipe(Kind::Echolink, None, &status);
                Some(status)
            } else {
                None
            };
            // command_messages compiled every fixed mapping and macro Message action in this scope.
            for key in commands.language.mapping_messages() {
                add_recipe(Kind::Command, None, &command_recipes[key]);
            }
            for name in commands.language.macros.keys() {
                let (b, actions) = commands.named_macro(name).ok_or(Fault::Invalid)?;
                for a in actions {
                    if let rpt_advanced_core::command_language::Action::Message(content, _) =
                        &a.action
                    {
                        add_recipe(Kind::Macro, Some(b.id), &command_recipes[content]);
                    }
                }
            }
            for (name, recipe) in &messages.recipes {
                add_recipe(Kind::Message, Some(messages.effective[name].0.id), recipe);
            }
            for ((kind, name), (b, _)) in &media.members {
                if let Some(recipe) = media.recipe(*kind, name) {
                    add_recipe(*kind, Some(b.id), recipe);
                }
            }
            for ((kind, name), (b, _)) in &station.effective {
                if *kind == Kind::Sensor
                    && let Some(recipe) = station.labels.get(name.as_str())
                {
                    add_recipe(*kind, Some(b.id), recipe);
                }
                if *kind == Kind::Alarm {
                    for field in ["trip_message", "clear_message", "repeat_message"] {
                        if let Some(recipe) = station
                            .alarm_messages
                            .get(&(name.as_str().to_owned(), field))
                        {
                            add_recipe(*kind, Some(b.id), recipe);
                        }
                    }
                }
            }
            for warnings in [&telemetry.warnings, &messages.warnings, &station.warnings] {
                out.warnings
                    .extend(warnings.iter().copied().map(Diagnostic::Resource));
            }
            out.sources.insert(
                (scope, Kind::TelemetrySettings, None),
                sources::selected(&media.effective, |p| telemetry.source(p)),
            );
            for ((kind, key), (b, fields)) in &media.members {
                out.sources.insert(
                    (scope, *kind, Some(b.id)),
                    sources::selected(fields, |p| telemetry.member_source(*kind, key, p)),
                );
            }
            for (key, (b, fields)) in &messages.effective {
                out.sources.insert(
                    (scope, Kind::Message, Some(b.id)),
                    sources::selected(fields, |p| {
                        messages.source(key, p).or_else(|| match p {
                            ["speech", "model"] => telemetry.source(&["speech", "voice"]),
                            ["speech" | "morse", ..] => telemetry.source(p),
                            _ => None,
                        })
                    }),
                );
            }
            for ((kind, key), (b, fields)) in &station.effective {
                out.sources.insert(
                    (scope, *kind, Some(b.id)),
                    sources::selected(fields, |p| station.source(*kind, key, p)),
                );
            }
            out.fixed_effective.insert(
                (scope, Kind::TelemetrySettings),
                Value::Object(media.effective.clone()),
            );
            for (binding, fields) in media
                .members
                .values()
                .chain(messages.effective.values())
                .chain(station.effective.values())
            {
                out.set_effective(scope, *binding, Value::Object(fields.clone()));
            }
            out.local.extend(telemetry.local.clone());
            out.local.extend(messages.local.clone());
            out.local.extend(station.local.clone());
            let events = candidate
                .event_profiles(&commands, zone)
                .map_err(|_| Fault::Conflict)?;
            out.warnings
                .extend(events.warnings.iter().copied().map(Diagnostic::Resource));
            out.local.extend(events.local.clone());
            for event in &events.events {
                let warnings = event
                    .start
                    .warnings
                    .iter()
                    .chain(event.end.iter().flat_map(|end| &end.warnings))
                    .map(|w| w.command.binding)
                    .collect();
                out.event_links.insert(
                    (scope, event.binding.id),
                    EventLinks {
                        start: event.start.command.binding,
                        end: event.end.as_ref().map(|end| end.command.binding),
                        warnings,
                        timezones: event_timezones(event)?,
                    },
                );
                let mut body = json!({"start":boundary(&event.start),"restart_recovery":event.restart_recovery});
                if let Some(end) = &event.end {
                    body["end"] = boundary(end);
                }
                if let Some(v) = event.sequence_number {
                    body["sequence_number"] = json!(v);
                }
                if let Some(name) = events.names.get(&event.binding.id) {
                    body["name"] = json!(name);
                }
                if !event.replace_permanent.is_empty() {
                    body["replace_permanent"] = json!(
                        event
                            .replace_permanent
                            .iter()
                            .map(|(_, key)| key.as_str())
                            .collect::<Vec<_>>()
                    );
                }
                out.set_effective(scope, event.binding, body);
            }
            scopes.insert(
                scope,
                ScopeConfiguration {
                    metadata: e,
                    commands,
                    policy,
                    mailboxes,
                    messages: Arc::new(messages),
                    command_messages: Arc::new(command_recipes),
                    echo_status,
                    telemetry,
                    media,
                    equipment: station,
                    permanent: groups,
                    events,
                },
            );
        }
        let active = |(scope, state): (&Scope, &ScopeConfiguration)| {
            matches!(scope, Scope::Site(_)) || state.metadata.enabled
        };
        // All authored physical relationships remain checked even when a port is dormant.
        if scopes.iter().any(|entry| !active(entry)) {
            equipment::ScopedEquipment::validate_owners(scopes.values().map(|s| &s.equipment))
                .map_err(|_| Fault::Conflict)?;
        }
        let mut acquisition = equipment::ScopedEquipment::acquisition_plan(
            scopes
                .iter()
                .filter(|entry| active(*entry))
                .map(|(_, s)| &s.equipment),
        )
        .map_err(|_| Fault::Conflict)?;
        super::devices::coalesce_aliases(
            &mut acquisition,
            &devices.devices,
            super::devices::device_number,
        )?;
        let direct_serial = acquisition.values().any(|settings| {
            settings
                .inputs
                .iter()
                .filter(|pin| pin.enabled)
                .filter_map(|pin| pin.endpoint.as_ref())
                .chain(
                    settings
                        .outputs
                        .iter()
                        .filter(|pin| pin.enabled)
                        .filter_map(|pin| pin.endpoint.as_ref()),
                )
                .any(|pin| pin.backend == rpt_advanced_core::config::SiteBackend::Serial)
        });
        if direct_serial
            && registry
                .port_keys()
                .filter_map(|(_, id)| radio.port(id))
                .any(|port| {
                    use rpt_advanced_core::config::resources::profiles::radio::{
                        RemoteBackend, SignalSource,
                    };
                    let rig = &port.remote;
                    let cat = rig.enabled && rig.backend == Some(RemoteBackend::Hamlib)
                        || port.signals.tx.ptt.source == SignalSource::Hamlib;
                    port.metadata.enabled
                        && cat
                        && (rig.hamlib_model.as_deref() != Some("RIG_MODEL_DUMMY")
                            && rig.hamlib_device().is_none()
                            || ["rig_pathname", "ptt_pathname", "dcd_pathname"]
                                .into_iter()
                                .filter_map(|name| rig.hamlib_options.get(name))
                                .any(|path| {
                                    std::fs::metadata(path).is_err()
                                        && !path.rsplit_once(':').is_some_and(|(host, port)| {
                                            !host.is_empty()
                                                && !host.contains('/')
                                                && port
                                                    .parse::<u16>()
                                                    .is_ok_and(|number| number != 0)
                                        })
                                }))
                })
        {
            return Err(Fault::Conflict);
        }
        radio
            .borrow_equipment_pins(
                &mut acquisition,
                &devices.devices,
                super::devices::same_device,
            )
            .map_err(|_| Fault::Conflict)?;
        out.add_sources(registry, &radio);
        let runtime = Arc::new(RuntimeConfiguration {
            registry: registry.clone(),
            radio,
            protocols: profiles,
            scopes,
            acquisition,
            devices: devices.devices,
        });
        Ok(Self {
            public: out,
            runtime,
            inputs: Arc::clone(inputs),
        })
    }
}

impl Projections {
    fn set_effective(&mut self, scope: Scope, binding: Binding, value: Value) {
        self.effective.insert((scope, binding.id), (binding, value));
    }

    pub(super) fn effective(&self, scope: Scope, id: Id) -> Option<&Value> {
        self.effective.get(&(scope, id)).map(|(_, value)| value)
    }

    fn protocol<T>(&mut self, scope: Scope, p: &ProtocolProfile<T>, mut fields: Value) {
        let public = fields.as_object_mut().expect("public protocol fields");
        public.retain(|_, v| !v.is_null());
        if let Some(provider) = public.get_mut("provider").and_then(Value::as_object_mut) {
            provider.retain(|_, v| !v.is_null());
        }
        if p.binding.kind == Kind::Echolink
            && public.get("node_number").and_then(Value::as_u64) == Some(0)
        {
            public.remove("node_number");
        }
        let t = p.jitter.timing();
        fields["jitter"] = json!({"timing":{"minimum_ms":t.minimum_ms,"initial_ms":t.initial_ms,"maximum_ms":t.maximum_ms}});
        for (key, field) in [
            ("initial_ms", JitterField::Initial),
            ("minimum_ms", JitterField::Minimum),
            ("maximum_ms", JitterField::Maximum),
        ] {
            self.sources
                .entry((scope, p.binding.kind, None))
                .or_default()
                .insert(
                    format!("/jitter/timing/{key}"),
                    p.jitter.selected_source(field).resource.into(),
                );
        }
        self.set_effective(scope, p.binding, fields);
    }

    pub fn normalized(&self, b: Binding) -> Result<Fields, Fault> {
        self.local.get(&b.id).cloned().ok_or(Fault::Unavailable)
    }
}

/// A calendar expression can select a different zone at each boundary and warning.
fn event_timezones(event: &Event) -> Result<BTreeMap<String, String>, Fault> {
    let mut zones = BTreeMap::new();
    let mut insert = |path, recurrence: &Recurrence| -> Result<(), Fault> {
        let zone = recurrence
            .effective_zone()
            .map_err(|_| Fault::Unavailable)?;
        zones.insert(path, zone.to_owned());
        Ok(())
    };
    for (path, boundary) in
        std::iter::once(("/start", &event.start)).chain(event.end.as_ref().map(|end| ("/end", end)))
    {
        if let Trigger::Calendar(recurrence) = &boundary.at {
            insert(format!("{path}/at"), recurrence)?;
        }
        for (index, warning) in boundary.warnings.iter().enumerate() {
            insert(format!("{path}/warnings/{index}/at"), &warning.at)?;
        }
    }
    Ok(zones)
}

fn boundary(b: &Boundary) -> Value {
    let at = match &b.at {
        Trigger::ControllerStart => "controller_start",
        Trigger::Calendar(r) => r.source(),
    };
    json!({"at":at,"macro":b.command.key,"politeness_minutes":b.politeness_minutes,
        "warnings":b.warnings.iter().map(|w|json!({"at":w.at.source(),"macro":w.command.key})).collect::<Vec<_>>()})
}

fn echo_public(s: &EchoLinkSettings) -> Value {
    json!({"enabled":s.enabled,"callsign":s.callsign,"node_number":s.node_number,"name":s.name,"location":s.location,
        "email":s.email,"status_message":s.status_message,"latitude":s.latitude,"longitude":s.longitude,
        "frequency_mhz":s.frequency_mhz,"tone_hz":s.tone_hz,"power_w":s.power_w,"antenna_height_m":s.antenna_height_m,
        "antenna_gain_db":s.antenna_gain_db,"antenna_direction_deg":s.antenna_direction_deg,"directory_servers":s.directory_servers,
        "aprs_server":s.aprs_server,"max_stations":s.max_stations,"max_pending_handshakes":s.max_pending_handshakes,
        "timing":{"heartbeat_interval_ms":s.heartbeat_interval_ms,"heartbeat_timeout_ms":s.heartbeat_timeout_ms,
            "connect_timeout_ms":s.connect_timeout_ms,"directory_timeout_ms":s.directory_timeout_ms,
            "registration_refresh_ms":s.registration_refresh_ms,"directory_refresh_ms":s.directory_refresh_ms,
            "directory_retry_ms":s.directory_retry_ms,"directory_freshness_ms":s.directory_freshness_ms},
        "rx":{"gain_db":s.receive_gain_db},"tx":{"gain_db":s.transmit_gain_db},
        "announcement":match s.announcement{EchoLinkAnnouncement::Off=>"off",EchoLinkAnnouncement::Node=>"node",EchoLinkAnnouncement::Callsign=>"callsign",EchoLinkAnnouncement::Both=>"both"},
        "telemetry":match s.telemetry{EchoLinkTelemetry::Off=>"off",EchoLinkTelemetry::On=>"on",EchoLinkTelemetry::Follow=>"follow",EchoLinkTelemetry::Demand=>"demand"},
        "telemetry_dynamic":s.telemetry_dynamic,"transport":match s.transport{EchoLinkTransport::Direct=>"direct",EchoLinkTransport::Proxy=>"proxy"},
        "bind_address":s.bind_address.to_string(),"audio_port":s.audio_port,"allow":s.allow,"deny":s.deny})
}

#[cfg(test)]
#[test]
fn sparse_command_settings_and_named_macro_keep_their_own_fields() {
    use crate::fixture::station::{SITE, prepare};

    let settings = json!({"maximum_digits": 24, "muting": false});
    let actions = json!({"actions": [{"action": "pause", "timing": {"duration_ms": 200}}]});
    let prepared = prepare(
        &[],
        &[
            (SITE, Kind::Command, "", settings.clone()),
            (SITE, Kind::Macro, "pause_once", actions.clone()),
        ],
    );
    for (kind, expected) in [(Kind::Command, settings), (Kind::Macro, actions)] {
        let binding = prepared
            .runtime()
            .registry
            .bindings()
            .find(|b| b.kind == kind)
            .unwrap();
        assert_eq!(
            Value::Object(prepared.public.normalized(binding).unwrap()),
            expected
        );
    }
}

#[cfg(test)]
#[test]
fn device_aliases_must_agree_before_configuration_is_prepared() {
    use crate::fixture::station::{SITE, try_prepare};

    // Preparation reads character-device identities without opening either path.
    let device = |name: &str, baud| json!({"type":"serial", "device":name, "baud":baud});
    let mut settings = [
        (SITE, Kind::Device, "primary", device("/dev/null", 9_600)),
        (SITE, Kind::Device, "alias", device("/dev/./null", 19_200)),
    ];
    assert!(matches!(try_prepare(&[], &settings), Err(Fault::Conflict)));

    settings[1].3 = device("/dev/./null", 9_600);
    let accepted = try_prepare(&[], &settings).unwrap();
    assert_eq!(accepted.runtime().devices.len(), 2);
}

#[cfg(test)]
#[test]
fn required_english_failure_identifies_the_package_without_exposing_catalog_bytes() {
    use crate::fixture::ERROR_LOGS;
    use rpt_advanced_core::messages::MessageCatalog;

    ERROR_LOGS.with_borrow_mut(Vec::clear);
    let result =
        MessageCatalog::from_sources("en-US", "broken = {", None).map_err(required_catalog_error);
    assert!(matches!(result, Err(Fault::Unavailable)));
    ERROR_LOGS.with_borrow(|logs| {
        assert_eq!(
            logs.as_slice(),
            &[(
                libc::LOG_ERR,
                "rpt_advanced: missing or invalid required en-US catalog from rpt-advanced-lang-en-us"
                    .into()
            )]
        );
    });
}

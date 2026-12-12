//! Authenticated drafts, native session ownership, and one normal port adoption.

use super::*;
use crate::commissioning::{
    self as radio, Command, Input, PortHardware, Reading, Selection, Settings,
};
use rpt_advanced_core::config::resources::{PortKey, profiles::radio::RadioPortProfile};
use rptadv_peer_support::https::BrowserPrincipal;
use serde_json::Map;

const MEDIA: &str = "application/hal+json";
const LIFETIME: Duration = Duration::from_secs(radio::LEASE_SECONDS);
type WriteReceipt<P> = (Response<Vec<u8>>, Option<(String, P)>);

#[derive(Default)]
pub(super) struct Book(BTreeMap<Id, Lease>);

enum Save {
    Idle,
    Pending,
    Uncertain(String),
    Saved(Value),
}

struct Lease {
    principal: BrowserPrincipal,
    hardware: PortHardware,
    reading: Reading,
    revision: String,
    until: Instant,
    version: u64,
    open: bool,
    save: Save,
    set_site_mode: bool,
    tx_signaling_level_explicit: bool,
    sa818_devices: Vec<String>,
    sa818_channel: Option<crate::commissioning_sa818::Channel>,
    sa818_readback: Sa818Readback,
    sa818_program_uncertain: bool,
}

enum Sa818Readback {
    Idle,
    Verified(crate::commissioning_sa818::Channel),
    Unavailable,
}

impl Lease {
    fn etag(&self, path: &str) -> String {
        validator(path, &self.revision, &json!(self.version))
    }

    fn channel_matches_mode(&self, channel: &crate::commissioning_sa818::Channel) -> bool {
        self.reading.settings.mode != radio::Mode::Simplex || channel.offset_hz == 0
    }

    fn sa818_ready(&self) -> bool {
        !self.sa818_program_uncertain
            && self
                .sa818_channel
                .as_ref()
                .is_none_or(|channel| self.channel_matches_mode(channel))
    }

    fn status(&self) -> &'static str {
        match self.save {
            Save::Idle => "idle",
            Save::Pending => "pending",
            Save::Uncertain(_) => "uncertain",
            Save::Saved(_) => "saved",
        }
    }
}

fn input<T: serde::de::DeserializeOwned>(req: &AdmittedRequest) -> Result<T, Fault> {
    if req.body.as_bytes().len() > 8192 {
        return Err(Fault::TooLarge);
    }
    let media = req
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok());
    if !media.is_some_and(|value| {
        matches!(
            value.split(';').next().map(str::trim),
            Some(MEDIA | "application/json")
        )
    }) {
        return Err(Fault::Media);
    }
    let value = rptadv_json::decode_value(req.body.as_bytes()).map_err(|_| Fault::Malformed)?;
    serde_json::from_value(value).map_err(|_| Fault::Invalid)
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(fields) => fields,
        _ => unreachable!("authored section object"),
    }
}

fn section(graph: &mut Graph<'_>, scope: Scope, kind: Kind, fields: Value) -> Result<(), Fault> {
    let binding = graph.ensure_section(scope, kind)?;
    graph.replace(binding, object(fields))
}

fn slug(name: &str, id: Id) -> PortKey {
    let mut key = String::new();
    for byte in name.trim().bytes() {
        if key.len() >= 40 {
            break;
        }
        if byte.is_ascii_alphanumeric() {
            key.push(char::from(byte.to_ascii_lowercase()));
        } else if !key.is_empty() && !key.ends_with('-') {
            key.push('-');
        }
    }
    let key = key.trim_end_matches('-');
    let key = if key.is_empty() { "radio" } else { key };
    PortKey::new(format!("{key}-{}", &id.to_string()[..8]))
}

fn pin(setting: &mut Value, pin: Option<&str>) {
    if let Some(pin) = pin {
        setting["pin"] = json!([pin]);
    }
}

fn transmit_routes(
    playback_channels: Option<u32>,
    output: radio::ToneOutput,
    signaling: bool,
) -> Result<(&'static str, &'static str), Fault> {
    use radio::ToneOutput::{A, B, Shared};

    let mono = playback_channels == Some(1);
    Ok(match (mono, output, signaling) {
        // Mono playback averages A and B. Give both lanes the calibrated signal.
        (true, Shared, true) => ("composite", "composite"),
        (true, Shared, false) => ("voice", "voice"),
        (true, A | B, _) => return Err(Fault::Invalid),
        (false, Shared, true) => ("composite", "disabled"),
        (false, A, true) => ("tone", "voice"),
        (false, B, true) => ("voice", "tone"),
        (false, A, false) => ("disabled", "voice"),
        (false, Shared | B, false) => ("voice", "disabled"),
    })
}

pub(super) fn stage_sections(
    graph: &mut Graph<'_>,
    id: Id,
    settings: &Settings,
    hardware: &PortHardware,
) -> Result<(), Fault> {
    let radioless = hardware
        .selected
        .selected_preset
        .is_some_and(radio::PresetId::radioless);
    if radioless
        && (settings.mode != radio::Mode::Simplex
            || settings.cos_source != radio::CosSource::Hardware
            || settings.tone_family != radio::ToneFamily::None
            || settings.tone_output != radio::ToneOutput::Shared
            || settings.deemphasis
            || settings.tx_preemphasis)
    {
        return Err(Fault::Invalid);
    }
    let name = settings.name.trim();
    let name = if name.is_empty() { "Radio setup" } else { name };
    let binding = graph.create_port(slug(name, id), Some(id))?;
    let scope = binding.scope;
    let profile = match settings.mode {
        radio::Mode::Simplex => factory_defaults::PortProfile::Simplex,
        radio::Mode::Repeater => factory_defaults::PortProfile::Repeater,
    };
    let metadata = object(json!({
        "name":name,
        "callsign":settings.callsign.trim().to_ascii_uppercase(),
        "inherit_from":"site",
        "enabled":true,
    }));
    let has_callsign = factory_defaults::has_station_callsign(&metadata, None);
    let catalog = graph.seed_port(scope, profile, has_callsign)?;
    graph.replace(binding, metadata)?;
    section(
        graph,
        scope,
        Kind::Interface,
        Value::Object(hardware.interface.clone()),
    )?;
    section(
        graph,
        scope,
        Kind::RxAudio,
        json!({"enabled":true,"input_gain_db":settings.rx_gain_db,
        "deemphasis":{"enabled":settings.deemphasis}}),
    )?;

    let squelch_source = if settings.cos_source == radio::CosSource::Dsp {
        "dsp"
    } else {
        "radio_interface_gpio"
    };
    let mut squelch = json!({
        "enabled": true, "source": squelch_source, "inverted": settings.cos_inverted,
        "level": settings.squelch_level,
    });
    if squelch_source != "dsp" {
        pin(&mut squelch, settings.cos_pin.as_deref());
    }
    let external = settings.rx_ctcss_source == radio::CtcssSource::External;
    let ctcss = settings.tone_family == radio::ToneFamily::Ctcss;
    let dcs = settings.tone_family == radio::ToneFamily::Dcs;
    if external
        && ctcss
        && settings.rx_tone_enabled
        && !hardware.selected.capabilities.external_ctcss
    {
        return Err(Fault::Invalid);
    }
    let mut rx_ctcss = json!({"enabled":ctcss && settings.rx_tone_enabled,
        "frequency_hz":settings.rx_ctcss_hz,"gain_db":settings.ctcss_gain_db,
        "source": if external {"radio_interface_gpio"} else {"dsp"}});
    if external {
        rx_ctcss["inverted"] = json!(settings.rx_ctcss_inverted);
    } else if ctcss && settings.rx_tone_enabled {
        rx_ctcss["tones_hz"] = json!([settings.rx_ctcss_hz]);
    }
    section(
        graph,
        scope,
        Kind::RxSignaling,
        json!({"squelch":squelch,"ctcss":rx_ctcss,"vad":{"enabled":false},
        "dcs":{"enabled":dcs && settings.rx_tone_enabled,"source":"dsp","code":settings.rx_dcs_code},
        "dtmf":{"gain_db":settings.dtmf_gain_db}}),
    )?;

    let mut ptt = profile
        .sections(&catalog)
        .find(|(kind, _)| *kind == Kind::TxSignaling)
        .and_then(|(_, section)| section.get("ptt").cloned())
        .unwrap_or_else(|| json!({}));
    ptt["source"] = json!(if !radioless && hardware.selected.capabilities.ptt {
        "radio_interface_gpio"
    } else {
        "none"
    });
    ptt["inverted"] = json!(settings.ptt_inverted);
    if !radioless && hardware.selected.capabilities.ptt {
        pin(&mut ptt, settings.ptt_pin.as_deref());
    }
    section(
        graph,
        scope,
        Kind::TxSignaling,
        json!({"ptt":ptt,
        "ctcss":{"enabled":ctcss && settings.tx_tone_enabled,"source":"dsp","frequency_hz":settings.tx_ctcss_hz,
                  "level_dbfs":settings.tx_signaling_level_dbfs},
        "dcs":{"enabled":dcs && settings.tx_tone_enabled,"source":"dsp","code":settings.tx_dcs_code,
                "level_dbfs":settings.tx_signaling_level_dbfs}}),
    )?;

    let signaling = (ctcss || dcs) && settings.tx_tone_enabled;
    let playback_channels = hardware
        .selected
        .audio
        .as_ref()
        .map(|pair| pair.playback_channels);
    let (output_a, output_b) = transmit_routes(playback_channels, settings.tone_output, signaling)?;
    // Slope from the 3 kHz reference. Leave 0.6 kHz for signaling when it is enabled.
    let peak_khz = if signaling { 4.4_f64 } else { 5.0_f64 };
    let ceiling = if radioless {
        -1.0
    } else {
        -10.5 + 20.0 * (peak_khz / 3.0).log10()
    };
    section(
        graph,
        scope,
        Kind::TxAudio,
        json!({"enabled":true,"output_a_assignment":output_a,
        "output_b_assignment":output_b,"preemphasis":{"enabled":settings.tx_preemphasis},
        "processing":{"peak_limiter":{"enabled":true,"ceiling_dbfs":ceiling}}}),
    )?;
    Ok(())
}

impl<R: Runtime> Backend<R> {
    fn require_commissioning<'a>(
        &self,
        req: &'a AdmittedRequest,
    ) -> Result<&'a BrowserPrincipal, Fault> {
        if !self.runtime.supports_commissioning() || !req.connection.is_alive() {
            return Err(Fault::Unavailable);
        }
        req.browser_principal().ok_or(Fault::Forbidden)
    }

    fn commissioning_revision(&self) -> Result<Arc<Snapshot>, Fault> {
        let snapshot = self
            .cached
            .read()
            .expect("management snapshot")
            .clone()
            .ok_or(Fault::Unavailable)?;
        if snapshot.storage != "ready" || !self.runtime.permits_save(&snapshot.revision) {
            return Err(Fault::Conflict);
        }
        Ok(snapshot)
    }

    fn commissioning_multiport(snapshot: &Snapshot) -> Result<bool, Fault> {
        let config = snapshot.views.result.as_ref().map_err(|fault| *fault)?;
        config
            .public
            .local
            .get(&snapshot.registry.site_id())
            .and_then(|fields| fields.get("multiport"))
            .and_then(Value::as_bool)
            .ok_or(Fault::Storage)
    }

    fn compile_commissioning(
        &self,
        id: Id,
        revision: &str,
        settings: &Settings,
        hardware: &PortHardware,
    ) -> Result<RadioPortProfile, Fault> {
        let guard = self.store.files.try_edit().map_err(lock_error)?;
        let store = Transaction::new(&guard, self.store.limits);
        let selection = store.inspect()?;
        if selection.state.desired.revision.as_str() != revision {
            return Err(Fault::Conflict);
        }
        let mut graph = Graph::selected(&selection.desired);
        stage_sections(&mut graph, id, settings, hardware)?;
        if graph
            .members(
                Scope::Site(selection.desired.manifest().registry().site_id()),
                Kind::Metadata,
            )
            .len()
            > 1
            && !settings.multiport
        {
            return Err(Fault::Conflict);
        }
        let manifest = graph.manifest(fresh()?)?;
        let draft = graph.assemble(&manifest)?;
        let zone = crate::schedule_zone::capture();
        let prepared = PreparedConfiguration::prepare(&draft, zone.as_deref(), &self.inputs)?;
        prepared
            .runtime()
            .radio
            .port(id)
            .cloned()
            .ok_or(Fault::Invalid)
    }

    fn commissioning_links(&self, id: Id) -> Value {
        let path = format!("/commissioning/{id}/");
        let mut links = self.api.links(&path, "commissioning-session");
        links["up"] = self.api.href("/commissioning/");
        links
    }

    fn commissioning_body(&self, id: Id, lease: &Lease) -> Value {
        let remaining = lease
            .until
            .saturating_duration_since(Instant::now())
            .as_secs()
            .max(1);
        let saved = if let Save::Saved(receipt) = &lease.save {
            Some(receipt)
        } else {
            None
        };
        let (sa818_read_status, sa818_readback) = match &lease.sa818_readback {
            Sa818Readback::Idle => ("idle", None),
            Sa818Readback::Verified(channel) => ("verified", Some(channel)),
            Sa818Readback::Unavailable => ("unavailable", None),
        };
        json!({"interface":lease.hardware.selected,"settings":lease.reading.settings,
            "observations":lease.reading.observations,"result":lease.reading.result,
            "sa818_read_status":sa818_read_status,"sa818_readback":sa818_readback,
            "reference_heartbeat_seconds":radio::REFERENCE_HEARTBEAT_SECONDS,
            "sa818_devices":lease.sa818_devices,"sa818_channel":lease.sa818_channel,
            "sa818_program_uncertain":lease.sa818_program_uncertain,
            "lease_seconds":remaining,"save_state":lease.status(),"saved":saved,
            "_links":self.commissioning_links(id)})
    }

    fn commissioning_resource(
        &self,
        id: Id,
        lease: &Lease,
        path: &str,
        route: &Route,
        status: StatusCode,
    ) -> Response<Vec<u8>> {
        let mut reply = response(
            status,
            self.commissioning_body(id, lease),
            Some(route),
            MEDIA,
        );
        reply
            .headers_mut()
            .insert("etag", lease.etag(path).parse().expect("derived validator"));
        if status == StatusCode::CREATED {
            let location = format!("{}/commissioning/{id}/", self.api.mount);
            reply.headers_mut().insert(
                "location",
                location.parse().expect("canonical commissioning URL"),
            );
        }
        reply
    }

    pub(super) fn read_commissioning(
        &self,
        req: &AdmittedRequest,
        route: &Route,
        params: Parameters<'_>,
    ) -> Result<Response<Vec<u8>>, Fault> {
        let principal = self.require_commissioning(req)?;
        if route.target == Target::Commissioning {
            let snapshot = self.commissioning_revision()?;
            let mut interfaces = self.runtime.commissioning_inventory()?;
            let book = self.commissioning.lock().expect("commissioning sessions");
            for interface in &mut interfaces {
                if book.0.values().any(|lease| {
                    lease.open
                        && lease.hardware.selected.device_identifier == interface.device_identifier
                }) {
                    interface.available = false;
                }
            }
            let mut links = self.api.links("/commissioning/", "commissioning");
            links["up"] = self.api.href("/");
            let site_mode_writable = snapshot.registry.port_keys().next().is_none()
                && self
                    .access
                    .as_ref()
                    .ok_or(Fault::Forbidden)?
                    .browser_authority(principal)?
                    .permits(access::Permission::SiteAdministration, None);
            return Ok(response(
                StatusCode::OK,
                json!({"interfaces":interfaces,"site_mode_writable":site_mode_writable,
                "multiport":Self::commissioning_multiport(&snapshot)?,"_links":links}),
                Some(route),
                MEDIA,
            ));
        }
        let id = params.session.ok_or(Fault::Missing)?;
        let mut book = self.commissioning.lock().expect("commissioning sessions");
        let lease = owned(&mut book, id, principal)?;
        if let Save::Uncertain(revision) = &lease.save {
            let selected = self.cached.read().expect("management snapshot");
            if selected.as_ref().is_some_and(|snapshot| {
                snapshot.revision == *revision
                    && snapshot
                        .registry
                        .binding(Scope::Port(id), Kind::Metadata)
                        .is_some()
            }) {
                lease.save = Save::Saved(self.commissioning_receipt(id, revision));
            }
        }
        if lease.open && matches!(lease.save, Save::Idle) {
            lease.reading = self.runtime.commissioning_snapshot(id)?;
        }
        Ok(self.commissioning_resource(id, lease, req.target.path(), route, StatusCode::OK))
    }

    pub(super) fn process_commissioning(
        &self,
        req: AdmittedRequest,
        route: &Route,
        session: Option<Id>,
    ) {
        let result = self.write_commissioning(&req, route, session);
        match result {
            Ok((reply, adoption)) => {
                req.respond(reply);
                if let Some((revision, prepared)) = adoption {
                    let outcome = self.adopt(&revision, prepared);
                    let _ = self.finish_adoption(&revision, outcome);
                }
            }
            Err(fault) => {
                let relative = &req.target.path()[self.api.mount.len()..];
                let reply = error_response(&self.api, relative, &route.profile, fault, Some(route));
                req.respond(reply);
            }
        }
    }

    fn write_commissioning(
        &self,
        req: &AdmittedRequest,
        route: &Route,
        session: Option<Id>,
    ) -> Result<WriteReceipt<R::Prepared>, Fault> {
        let principal = self.require_commissioning(req)?;
        if route.target == Target::Commissioning && req.method == Method::POST {
            return self
                .start_commissioning(req, route, principal)
                .map(|reply| (reply, None));
        }
        let id = session.ok_or(Fault::Missing)?;
        let path = req.target.path();
        let mut book = self.commissioning.lock().expect("commissioning sessions");
        let lease = owned(&mut book, id, principal)?;
        require(&req.headers, &lease.etag(path))?;
        if req.method == Method::DELETE {
            if lease.open {
                self.runtime.commissioning_close(id)?;
            }
            book.0.remove(&id);
            let mut reply = Response::new(Vec::new());
            *reply.status_mut() = StatusCode::NO_CONTENT;
            return Ok((reply, None));
        }
        if req.method != Method::POST {
            return Err(Fault::Method);
        }
        let command: Command = input(req)?;
        if !matches!(lease.save, Save::Idle) {
            return Err(Fault::Conflict);
        }
        if !matches!(command, Command::Stop {})
            && self.commissioning_revision()?.revision != lease.revision
        {
            return Err(Fault::Conflict);
        }
        if matches!(command, Command::Test { .. }) && !lease.sa818_ready() {
            return Err(Fault::Conflict);
        }
        if let Command::ReadSa818 { device } | Command::UseSa818 { device } = &command {
            if !lease.open || !lease.sa818_devices.contains(device) {
                return Err(Fault::Invalid);
            }
            if matches!(command, Command::ReadSa818 { .. }) {
                lease.sa818_readback = match self.runtime.commissioning_read_sa818(id, device) {
                    Ok(channel) if channel.device == *device && channel.valid() => {
                        Sa818Readback::Verified(channel)
                    }
                    Ok(_) | Err(Fault::Unavailable) => Sa818Readback::Unavailable,
                    Err(fault) => return Err(fault),
                };
            } else {
                let Sa818Readback::Verified(channel) = &lease.sa818_readback else {
                    return Err(Fault::Conflict);
                };
                if channel.device != *device || lease.sa818_program_uncertain {
                    return Err(Fault::Conflict);
                }
                if !lease.channel_matches_mode(channel) {
                    return Err(Fault::Invalid);
                }
                if lease.sa818_channel.as_ref() != Some(channel) {
                    lease.hardware.sa818_restore = None;
                    lease.sa818_channel = Some(channel.clone());
                }
            }
            lease.version = lease.version.wrapping_add(1);
            lease.until = Instant::now() + LIFETIME;
            return Ok((
                self.commissioning_resource(id, lease, path, route, StatusCode::OK),
                None,
            ));
        }
        if let Command::ProgramSa818 { channel } = command {
            if !lease.open
                || !lease.sa818_devices.contains(&channel.device)
                || !channel.valid()
                || !lease.channel_matches_mode(&channel)
            {
                return Err(Fault::Invalid);
            }
            let mut settings = lease.reading.settings.clone();
            settings.deemphasis = true;
            settings.tx_preemphasis = true;
            let profile = if settings != lease.reading.settings {
                Some(self.compile_commissioning(id, &lease.revision, &settings, &lease.hardware)?)
            } else {
                None
            };
            let guard = self.store.files.try_edit().map_err(lock_error)?;
            if Transaction::new(&guard, self.store.limits)
                .inspect()?
                .state
                .desired
                .revision
                .as_str()
                != lease.revision
            {
                return Err(Fault::Conflict);
            }
            match self.runtime.commissioning_program_sa818(id, &channel) {
                Ok(reading) => {
                    lease.hardware.sa818_restore = None;
                    lease.sa818_readback = Sa818Readback::Idle;
                    lease.reading = if let Some(profile) = profile.as_ref() {
                        match self.runtime.commissioning_input(
                            id,
                            Input::Settings(settings),
                            Some(profile),
                        ) {
                            Ok(reading) => reading,
                            Err(fault) => {
                                lease.sa818_channel = None;
                                lease.sa818_program_uncertain = true;
                                lease.version = lease.version.wrapping_add(1);
                                return Err(fault);
                            }
                        }
                    } else {
                        reading
                    };
                    lease.sa818_channel = Some(channel);
                    lease.sa818_program_uncertain = false;
                    lease.version = lease.version.wrapping_add(1);
                    lease.until = Instant::now() + LIFETIME;
                    return Ok((
                        self.commissioning_resource(id, lease, path, route, StatusCode::OK),
                        None,
                    ));
                }
                Err(Fault::Unavailable) => {
                    lease.hardware.sa818_restore = None;
                    lease.sa818_channel = None;
                    lease.sa818_readback = Sa818Readback::Idle;
                    lease.sa818_program_uncertain = true;
                    lease.version = lease.version.wrapping_add(1);
                    return Err(Fault::Unavailable);
                }
                Err(fault) => return Err(fault),
            }
        }
        if matches!(command, Command::Save {}) {
            drop(book);
            return self.save_commissioning(id, route);
        }

        if !lease.open && !matches!(command, Command::Stop {} | Command::Keepalive {}) {
            let profile = self.compile_commissioning(
                id,
                &lease.revision,
                &lease.reading.settings,
                &lease.hardware,
            )?;
            lease.reading = self.runtime.commissioning_open(
                id,
                &lease.hardware,
                &lease.reading.settings,
                &lease.revision,
                &profile,
            )?;
            lease.open = true;
        }
        let renewing = matches!(command, Command::Keepalive {});
        if lease.open {
            let mut tx_signaling_level_explicit = lease.tx_signaling_level_explicit;
            let (input, candidate) = match command {
                Command::Settings { settings } => {
                    let current = &lease.reading.settings;
                    let (next, level_explicit) =
                        current.update_with_tx_start(settings, tx_signaling_level_explicit)?;
                    tx_signaling_level_explicit = level_explicit;
                    if !lease.set_site_mode && next.multiport != current.multiport {
                        return Err(Fault::Forbidden);
                    }
                    let profile = if current.same_except_output_gains(&next) {
                        None
                    } else {
                        Some(self.compile_commissioning(
                            id,
                            &lease.revision,
                            &next,
                            &lease.hardware,
                        )?)
                    };
                    (Input::Settings(next), profile)
                }
                Command::Measure { kind } => {
                    if lease
                        .hardware
                        .selected
                        .selected_preset
                        .is_some_and(radio::PresetId::radioless)
                        && kind != radio::Measurement::Voice
                    {
                        return Err(Fault::Invalid);
                    }
                    let input = match &lease.sa818_channel {
                        Some(channel)
                            if lease.hardware.selected.capabilities.dsp_squelch
                                && matches!(
                                    kind,
                                    radio::Measurement::Noise | radio::Measurement::Squelch
                                ) =>
                        {
                            Input::Sa818Measure(kind, channel.clone())
                        }
                        _ => Input::Measure(kind),
                    };
                    (input, None)
                }
                Command::Test { signal } => (Input::Test(signal), None),
                Command::Stop {} => (Input::Stop, None),
                Command::Keepalive {} => (Input::Keepalive, None),
                Command::ReadSa818 { .. }
                | Command::UseSa818 { .. }
                | Command::ProgramSa818 { .. } => {
                    unreachable!("hardware programming handled before settings")
                }
                Command::Save {} => unreachable!("durable operation handled separately"),
            };
            lease.reading = self
                .runtime
                .commissioning_input(id, input, candidate.as_ref())?;
            lease.tx_signaling_level_explicit = tx_signaling_level_explicit;
        }
        if !renewing {
            lease.version = lease.version.wrapping_add(1);
        }
        lease.until = Instant::now() + LIFETIME;
        Ok((
            self.commissioning_resource(id, lease, path, route, StatusCode::OK),
            None,
        ))
    }

    fn start_commissioning(
        &self,
        req: &AdmittedRequest,
        route: &Route,
        principal: &BrowserPrincipal,
    ) -> Result<Response<Vec<u8>>, Fault> {
        let selection: Selection = input(req)?;
        if !selection.valid() {
            return Err(Fault::Invalid);
        }
        let snapshot = self.commissioning_revision()?;
        let mut book = self.commissioning.lock().expect("commissioning sessions");
        if book.0.len() >= 16
            || book
                .0
                .values()
                .any(|lease| lease.principal == *principal && !matches!(lease.save, Save::Saved(_)))
        {
            return Err(Fault::Conflict);
        }
        let hardware = self.runtime.commissioning_bind(&selection)?;
        if !hardware.selected.available
            || book.0.values().any(|lease| {
                lease.open
                    && lease.hardware.selected.device_identifier
                        == hardware.selected.device_identifier
            })
        {
            return Err(Fault::Conflict);
        }
        let id = fresh()?;
        let set_site_mode = snapshot.registry.port_keys().next().is_none()
            && self
                .access
                .as_ref()
                .ok_or(Fault::Forbidden)?
                .browser_authority(principal)?
                .permits(access::Permission::SiteAdministration, None);
        let multiport = Self::commissioning_multiport(&snapshot)?;
        let mut settings = Settings {
            multiport,
            cos_source: if !hardware.selected.capabilities.dsp_squelch
                && hardware.selected.capabilities.cos
            {
                radio::CosSource::Hardware
            } else {
                radio::CosSource::Dsp
            },
            ..Settings::default()
        };
        if let Some(preset) = hardware.selected.selected_preset {
            preset.seed(&mut settings);
        }
        let profile = self.compile_commissioning(id, &snapshot.revision, &settings, &hardware)?;
        let reading = self.runtime.commissioning_open(
            id,
            &hardware,
            &settings,
            &snapshot.revision,
            &profile,
        )?;
        let lease = Lease {
            principal: principal.clone(),
            hardware,
            reading,
            revision: snapshot.revision.clone(),
            until: Instant::now() + LIFETIME,
            version: 0,
            open: true,
            save: Save::Idle,
            set_site_mode,
            tx_signaling_level_explicit: false,
            sa818_devices: self.runtime.commissioning_sa818_devices(),
            sa818_channel: None,
            sa818_readback: Sa818Readback::Idle,
            sa818_program_uncertain: false,
        };
        let path = format!("{}/commissioning/{id}/", self.api.mount);
        let reply = self.commissioning_resource(id, &lease, &path, route, StatusCode::CREATED);
        book.0.insert(id, lease);
        Ok(reply)
    }

    fn commissioning_receipt(&self, id: Id, revision: &str) -> Value {
        let path = format!("/configuration/ports/{id}/");
        let mut links = self.api.links(&path, "port");
        links["up"] = self.api.href("/configuration/ports/");
        links["rpt:changes"] = self.api.href("/changes/");
        json!({"created":id.to_string(),"desired_revision":revision,"location":format!("{}{path}", self.api.mount),"_links":links})
    }

    fn save_commissioning(
        &self,
        id: Id,
        route: &Route,
    ) -> Result<WriteReceipt<R::Prepared>, Fault> {
        let mut book = self.commissioning.lock().expect("commissioning sessions");
        let lease = book.0.get_mut(&id).ok_or(Fault::Gone)?;
        if !lease.sa818_ready() {
            return Err(Fault::Conflict);
        }
        if lease.reading.settings.name.trim().is_empty()
            || lease.reading.settings.callsign.trim().is_empty()
        {
            return Err(Fault::Invalid);
        }
        let guard = self.store.files.try_edit().map_err(lock_error)?;
        self.admit_writer(&guard, None)?;
        let transaction = Transaction::new(&guard, self.store.limits).with_write_key(&self.key);
        let selected = transaction.inspect()?;
        let snapshot = self.snapshot(&selected, None)?;
        if snapshot.revision != lease.revision || !self.runtime.permits_save(&snapshot.revision) {
            return Err(Fault::Conflict);
        }
        if selected.status == StartupStatus::SecretsUnavailable {
            return Err(Fault::Unavailable);
        }
        if selected.bookkeeping_fault || selected.status == StartupStatus::StorageFault {
            return Err(Fault::Storage);
        }

        // Snapshot automatic measurements before releasing the physical owner for normal activation.
        if lease.open {
            lease.reading = self.runtime.commissioning_input(id, Input::Stop, None)?;
            lease.hardware = self.runtime.commissioning_finish(id)?;
            lease.open = false;
        }
        if let Some(channel) = &lease.sa818_channel {
            // Remember the physical UART so a later setup cannot offer it for a different port.
            lease
                .hardware
                .interface
                .insert("serial".into(), json!({"device":channel.device}));
        }
        let mut graph = Graph::selected(&selected.desired);
        if lease.set_site_mode
            && snapshot.registry.port_keys().next().is_none()
            && lease.reading.settings.multiport != Self::commissioning_multiport(&snapshot)?
        {
            let site = snapshot.registry.site_id();
            let binding = snapshot
                .registry
                .binding(Scope::Site(site), Kind::Metadata)
                .ok_or(Fault::Storage)?;
            let mut fields = snapshot
                .views
                .result
                .as_ref()
                .map_err(|fault| *fault)?
                .public
                .normalized(binding)?;
            fields.insert("multiport".into(), json!(lease.reading.settings.multiport));
            graph.replace(binding, fields)?;
        }
        stage_sections(&mut graph, id, &lease.reading.settings, &lease.hardware)?;
        let revision = fresh()?;
        let manifest = graph.manifest(revision)?;
        let progress = self.save_progress.track();
        let zone = crate::schedule_zone::capture();
        let monitor_baseline = lease.hardware.sa818_restore.clone().filter(|channel| {
            lease.reading.settings.cos_source == radio::CosSource::Dsp
                && lease.sa818_channel.as_ref() == Some(channel)
        });
        lease.save = Save::Pending;
        drop(book);

        let mut attempted_monitor = false;
        let prepared = self.publish_graph(
            (&transaction, &selected),
            (&graph, &manifest),
            &[],
            &progress,
            zone.as_deref(),
            || {
                if let Some(channel) = &monitor_baseline {
                    attempted_monitor = true;
                    crate::commissioning_sa818::retune(&channel.monitor())
                        .map_err(|_| TransactionError::Conflict)?;
                }
                Ok(())
            },
        );
        let rollback = attempted_monitor
            && prepared.is_err()
            && transaction
                .inspect()
                .is_ok_and(|state| state.state.desired.revision.as_str() == snapshot.revision);
        let restore_failed = rollback
            && monitor_baseline
                .as_ref()
                .is_some_and(|channel| crate::commissioning_sa818::retune(channel).is_err());
        drop(guard);
        #[cfg(test)]
        if prepared.is_ok() {
            self.runtime.after_publication();
        }
        let receipt = self.commissioning_receipt(id, &revision.to_string());
        let mut book = self.commissioning.lock().expect("commissioning sessions");
        let lease = book.0.get_mut(&id).ok_or(Fault::Gone)?;
        lease.until = Instant::now() + LIFETIME;
        lease.version = lease.version.wrapping_add(1);
        if restore_failed {
            lease.sa818_program_uncertain = true;
        }
        let prepared = match prepared {
            Ok(prepared) => {
                lease.save = Save::Saved(receipt.clone());
                prepared
            }
            Err(fault) => {
                lease.save = if matches!(fault, Fault::DurabilityUnknown | Fault::Storage) {
                    Save::Uncertain(revision.to_string())
                } else {
                    Save::Idle
                };
                return Err(fault);
            }
        };
        let mut reply = response(StatusCode::CREATED, receipt.clone(), Some(route), MEDIA);
        reply.headers_mut().insert(
            "location",
            receipt["location"]
                .as_str()
                .expect("port receipt URI")
                .parse()
                .expect("canonical port location"),
        );
        Ok((reply, Some((revision.to_string(), prepared))))
    }

    pub(super) fn expire_commissioning(&self, all: bool) {
        let now = Instant::now();
        let live = self.runtime.observed();
        let mut book = self.commissioning.lock().expect("commissioning sessions");
        let ids: Vec<_> = book
            .0
            .iter()
            .filter_map(|(id, lease)| {
                (all || lease.until <= now
                    || lease.open && live.active_revision.as_ref() != Some(&lease.revision))
                .then_some(*id)
            })
            .collect();
        for id in ids {
            if !book.0[&id].open || self.runtime.commissioning_close(id).is_ok() {
                book.0.remove(&id);
            }
        }
    }
}

fn owned<'a>(
    book: &'a mut Book,
    id: Id,
    principal: &BrowserPrincipal,
) -> Result<&'a mut Lease, Fault> {
    let lease = book.0.get_mut(&id).ok_or(Fault::Gone)?;
    if lease.principal != *principal {
        return Err(Fault::Missing);
    }
    if lease.until <= Instant::now() && !matches!(lease.save, Save::Pending) {
        return Err(Fault::Gone);
    }
    Ok(lease)
}

#[cfg(test)]
mod tests {
    use super::*;
    use radio::ToneOutput::{A, B, Shared};

    #[test]
    fn commissioning_reference_and_signaling_keep_the_same_voice_lane() {
        assert_eq!(
            transmit_routes(Some(2), A, false),
            Ok(("disabled", "voice"))
        );
        assert_eq!(transmit_routes(Some(2), A, true), Ok(("tone", "voice")));
        assert_eq!(
            transmit_routes(Some(2), B, false),
            Ok(("voice", "disabled"))
        );
        assert_eq!(transmit_routes(Some(2), B, true), Ok(("voice", "tone")));
        assert_eq!(
            transmit_routes(Some(1), Shared, false),
            Ok(("voice", "voice"))
        );
        assert_eq!(
            transmit_routes(Some(1), Shared, true),
            Ok(("composite", "composite"))
        );
        assert_eq!(transmit_routes(Some(1), B, true), Err(Fault::Invalid));
    }
}

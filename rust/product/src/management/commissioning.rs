//! Authenticated drafts, native session ownership, and one normal port adoption.

use super::*;
use crate::commissioning::{
    self as radio, Command, Input, PortHardware, Reading, Selection, Settings,
};
use rpt_advanced_core::config::resources::{
    PortKey,
    profiles::radio::{OutputRoute, RadioPortProfile},
};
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

impl Save {
    fn status(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Pending => "pending",
            Self::Uncertain(_) => "uncertain",
            Self::Saved(_) => "saved",
        }
    }

    fn expired(&self, until: Instant, now: Instant) -> bool {
        until <= now && !matches!(self, Self::Pending)
    }
}

struct Lease {
    principal: BrowserPrincipal,
    port: Id,
    hardware: PortHardware,
    reading: Reading,
    initial_settings: Option<ExistingSettings>,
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
        self.reading.settings.mode == radio::Mode::Repeater || channel.offset_hz == 0
    }

    fn sa818_ready(&self) -> bool {
        !self.sa818_program_uncertain
            && self
                .sa818_channel
                .as_ref()
                .is_none_or(|channel| self.channel_matches_mode(channel))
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

fn object(mut value: Value) -> Map<String, Value> {
    std::mem::take(value.as_object_mut().expect("authored section object"))
}

fn overlay(fields: &mut Map<String, Value>, values: Map<String, Value>) {
    for (key, value) in values {
        match value {
            Value::Null => {
                fields.remove(&key);
            }
            Value::Object(values) => {
                let current = fields.entry(key).or_insert_with(|| json!({}));
                if let Some(current) = current.as_object_mut() {
                    overlay(current, values);
                } else {
                    *current = Value::Object(values);
                }
            }
            other => {
                fields.insert(key, other);
            }
        }
    }
}

fn section(
    graph: &mut Graph<'_>,
    scope: Scope,
    kind: Kind,
    fields: Value,
    existing: bool,
) -> Result<(), Fault> {
    let values = object(fields);
    if existing && values.is_empty() {
        return Ok(());
    }
    let binding = graph.ensure_section(scope, kind)?;
    if existing {
        let mut fields = graph.section_fields(binding)?;
        overlay(&mut fields, values);
        graph.replace(binding, fields)
    } else {
        graph.replace(binding, values)
    }
}

fn changed_fields(next: &mut Value, initial: &Value) {
    let (Some(next), Some(initial)) = (next.as_object_mut(), initial.as_object()) else {
        return;
    };
    next.retain(|name, value| {
        let Some(prior) = initial.get(name) else {
            return true;
        };
        if value == prior {
            return false;
        }
        if value.is_object() && prior.is_object() {
            changed_fields(value, prior);
            return value.as_object().is_some_and(|fields| !fields.is_empty());
        }
        true
    });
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
    use radio::ToneOutput::{A, B, Shared, SharedB};

    let mono = playback_channels == Some(1);
    Ok(match (mono, output, signaling) {
        // Mono playback averages A and B. Give both lanes the calibrated signal.
        (true, Shared, true) => ("composite", "composite"),
        (true, Shared, false) => ("voice", "voice"),
        (true, A | B | SharedB, _) => return Err(Fault::Invalid),
        (false, Shared, true) => ("composite", "disabled"),
        (false, SharedB, true) => ("disabled", "composite"),
        (false, SharedB, false) => ("disabled", "voice"),
        (false, A, true) => ("tone", "voice"),
        (false, B, true) => ("voice", "tone"),
        (false, A, false) => ("disabled", "voice"),
        (false, Shared | B, false) => ("voice", "disabled"),
    })
}

pub(super) struct ExistingSettings {
    pub(super) settings: Settings,
    transmit_routes: [OutputRoute; 2],
}

pub(super) fn seed_existing(
    settings: &mut Settings,
    profile: &RadioPortProfile,
) -> ExistingSettings {
    use radio::{CosSource, CtcssSource, Mode, ToneFamily, ToneOutput};
    use rpt_advanced_core::config::resources::profiles::radio::{DigitalCode, SignalSource};
    let digital = |value: DigitalCode| {
        format!(
            "{:03o}{}",
            value.code,
            if value.inverted { 'I' } else { 'N' }
        )
    };
    let rx = &profile.signals.rx;
    let tx = &profile.signals.tx;
    let squelch = &rx.squelch;
    let pin = |pins: &[u8]| pins.first().map(u8::to_string);
    settings.name.clone_from(&profile.metadata.name);
    settings.callsign.clone_from(&profile.metadata.callsign);
    settings.mode = if profile.general.full_duplex() {
        Mode::Repeater
    } else if profile.general.parrot_enabled && profile.general.parrot_unlinked_only {
        Mode::SimplexRepeater
    } else {
        Mode::Simplex
    };
    settings.deemphasis = profile.rx_audio.deemphasis.enabled;
    settings.tx_preemphasis = profile.tx_audio.preemphasis.enabled;
    settings.cos_source = if squelch.binding.source == SignalSource::Dsp {
        CosSource::Dsp
    } else {
        CosSource::Hardware
    };
    settings.cos_pin = pin(&squelch.binding.pins);
    settings.cos_inverted = squelch.binding.inverted;
    settings.squelch_level = squelch.level as u16;
    settings.ptt_pin = pin(&tx.ptt.pins);
    settings.ptt_inverted = tx.ptt.inverted;
    settings.rx_gain_db = profile.rx_audio.input_gain_db;
    settings.dtmf_gain_db = rx.dtmf_gain_db;
    settings.ctcss_gain_db = rx.ctcss.gain_db;
    settings.rx_ctcss_hz = f64::from(rx.ctcss.tones.frequency) / 10.0;
    settings.tx_ctcss_hz = f64::from(tx.ctcss.tones.frequency) / 10.0;
    settings.rx_dcs_code = digital(rx.dcs.code);
    settings.tx_dcs_code = digital(tx.dcs.code);
    settings.rx_ctcss_source = if rx.ctcss.binding.source == SignalSource::Dsp {
        CtcssSource::Dsp
    } else {
        CtcssSource::External
    };
    settings.rx_ctcss_inverted = rx.ctcss.binding.inverted;
    settings.tx_signaling_level_dbfs = if tx.dcs.enabled {
        tx.dcs.level_dbfs
    } else {
        tx.ctcss.level_dbfs
    };
    settings.tone_output = match profile.tx_audio.routes {
        [OutputRoute::Tone, _] => ToneOutput::A,
        [_, OutputRoute::Tone] => ToneOutput::B,
        [
            OutputRoute::Disabled,
            OutputRoute::Voice | OutputRoute::Composite,
        ] => ToneOutput::SharedB,
        _ => ToneOutput::Shared,
    };
    let family = |ctcss, dcs| {
        if ctcss {
            ToneFamily::Ctcss
        } else if dcs {
            ToneFamily::Dcs
        } else {
            ToneFamily::None
        }
    };
    settings.set_tone_families(
        family(rx.ctcss.enabled, rx.dcs.enabled),
        family(tx.ctcss.enabled, tx.dcs.enabled),
    );
    ExistingSettings {
        settings: settings.clone(),
        transmit_routes: profile.tx_audio.routes,
    }
}

fn radio_settings(settings: &Settings, hardware: &PortHardware, radioless: bool) -> [Value; 4] {
    use radio::{CosSource, CtcssSource, ToneFamily};

    let cos_source = if settings.cos_source == CosSource::Dsp {
        "dsp"
    } else {
        "radio_interface_gpio"
    };
    let mut squelch = json!({
        "enabled":true,"source":cos_source,"inverted":settings.cos_inverted,
        "level":settings.squelch_level,
    });
    if settings.cos_source == CosSource::Hardware {
        pin(&mut squelch, settings.cos_pin.as_deref());
    }
    let rx = settings.receive_tone_family();
    let tx = settings.transmit_tone_family();
    let external = rx == ToneFamily::Ctcss && settings.rx_ctcss_source == CtcssSource::External;
    let mut rx_ctcss = json!({"enabled":rx == ToneFamily::Ctcss,
        "frequency_hz":settings.rx_ctcss_hz,"gain_db":settings.ctcss_gain_db,
        "source":if external {"radio_interface_gpio"} else {"dsp"}});
    if external {
        rx_ctcss["inverted"] = json!(settings.rx_ctcss_inverted);
    } else if rx == ToneFamily::Ctcss {
        rx_ctcss["tones_hz"] = json!([settings.rx_ctcss_hz]);
    }

    let ptt_available = !radioless && hardware.selected.capabilities.ptt;
    let mut ptt = json!({"source":if ptt_available {"radio_interface_gpio"} else {"none"},
        "inverted":settings.ptt_inverted});
    if ptt_available {
        pin(&mut ptt, settings.ptt_pin.as_deref());
    }
    [
        json!({"enabled":true,"input_gain_db":settings.rx_gain_db,
            "deemphasis":{"enabled":settings.deemphasis}}),
        json!({"squelch":squelch,"ctcss":rx_ctcss,"vad":{"enabled":false},
            "dcs":{"enabled":rx == ToneFamily::Dcs,"source":"dsp","code":settings.rx_dcs_code},
            "dtmf":{"gain_db":settings.dtmf_gain_db}}),
        json!({"ptt":ptt,"ctcss":{"enabled":tx == ToneFamily::Ctcss,"source":"dsp",
                "frequency_hz":settings.tx_ctcss_hz,"level_dbfs":settings.tx_signaling_level_dbfs},
            "dcs":{"enabled":tx == ToneFamily::Dcs,"source":"dsp","code":settings.tx_dcs_code,
                "level_dbfs":settings.tx_signaling_level_dbfs}}),
        json!({"enabled":true,"preemphasis":{"enabled":settings.tx_preemphasis}}),
    ]
}

pub(super) fn stage_sections(
    graph: &mut Graph<'_>,
    id: Id,
    settings: &Settings,
    hardware: &PortHardware,
    saved: Option<&ExistingSettings>,
) -> Result<(), Fault> {
    use radio::{CtcssSource, Mode, ToneFamily};

    let initial = saved.map(|saved| &saved.settings);
    let radioless = hardware
        .selected
        .selected_preset
        .is_some_and(radio::PresetId::radioless);
    let changes_radio_mode = initial.is_none_or(|prior| {
        prior.mode != settings.mode
            || prior.cos_source != settings.cos_source
            || prior.receive_tone_family() != settings.receive_tone_family()
            || prior.transmit_tone_family() != settings.transmit_tone_family()
            || prior.tone_output != settings.tone_output
            || prior.deemphasis != settings.deemphasis
            || prior.tx_preemphasis != settings.tx_preemphasis
    });
    if radioless
        && changes_radio_mode
        && (settings.mode != radio::Mode::Simplex
            || settings.cos_source != radio::CosSource::Hardware
            || settings.receive_tone_family() != radio::ToneFamily::None
            || settings.transmit_tone_family() != radio::ToneFamily::None
            || settings.tone_output != radio::ToneOutput::Shared
            || settings.deemphasis
            || settings.tx_preemphasis)
    {
        return Err(Fault::Invalid);
    }
    let name = settings.name.trim();
    let name = if name.is_empty() { "Radio setup" } else { name };
    let previous = graph.slot(Scope::Port(id), Kind::Metadata);
    let existing = initial.is_some();
    let binding = match previous {
        Some(binding) if existing => binding,
        None if !existing => graph.create_port(slug(name, id), Some(id))?,
        _ => return Err(Fault::Conflict),
    };
    let scope = binding.scope;
    let profile = match settings.mode {
        radio::Mode::Simplex | radio::Mode::SimplexRepeater => {
            factory_defaults::PortProfile::Simplex
        }
        radio::Mode::Repeater => factory_defaults::PortProfile::Repeater,
    };
    let mut metadata = json!({
        "name":name,
        "callsign":settings.callsign.trim().to_ascii_uppercase(),
    });
    if let Some(initial) = initial {
        if initial.name != settings.name || initial.callsign != settings.callsign {
            changed_fields(
                &mut metadata,
                &json!({"name":initial.name,"callsign":initial.callsign}),
            );
            let mut saved = graph.section_fields(binding)?;
            saved.extend(object(metadata));
            graph.replace(binding, saved)?;
        }
        if initial.mode != settings.mode {
            let mut changes = json!({});
            let full_duplex = settings.mode == Mode::Repeater;
            if (initial.mode == Mode::Repeater) != full_duplex {
                changes["duplex_mode"] = json!(if full_duplex { "full" } else { "half" });
            }
            if settings.mode == Mode::SimplexRepeater {
                changes["parrot"] = json!({"enabled":true,"unlinked_only":true});
            } else if initial.mode == Mode::SimplexRepeater {
                changes["parrot"] = json!({"enabled":false,"unlinked_only":false});
            }
            section(graph, scope, Kind::Radio, changes, true)?;
        }
    } else {
        metadata["inherit_from"] = json!("site");
        metadata["enabled"] = json!(true);
        let metadata = object(metadata);
        let catalog = graph
            .seed_port(
                scope,
                profile,
                factory_defaults::has_station_callsign(&metadata, None),
            )?
            .ok_or(Fault::Unavailable)?;
        if settings.mode == Mode::SimplexRepeater {
            let mut general = profile
                .sections(&catalog)
                .find_map(|(kind, fields)| (kind == Kind::Radio).then_some(fields))
                .unwrap_or_default();
            general.insert("duplex_mode".into(), json!("half"));
            general.insert(
                "parrot".into(),
                json!({"enabled":true,"unlinked_only":true}),
            );
            section(graph, scope, Kind::Radio, Value::Object(general), false)?;
        }
        graph.replace(binding, metadata)?;
    }

    let mut interface = hardware.interface.clone();
    if existing {
        interface.retain(|name, value| {
            if name != "audio" {
                return name == "serial";
            }
            let Some(audio) = value.as_object_mut() else {
                return false;
            };
            audio.retain(|field, _| {
                matches!(
                    field.as_str(),
                    "input_gain_db" | "output_a_gain_db" | "output_b_gain_db"
                )
            });
            !audio.is_empty()
        });
    }
    section(
        graph,
        scope,
        Kind::Interface,
        Value::Object(interface),
        existing,
    )?;

    let rx = settings.receive_tone_family();
    let tx = settings.transmit_tone_family();
    let external = rx == ToneFamily::Ctcss && settings.rx_ctcss_source == CtcssSource::External;
    let new_external = initial.is_none_or(|prior| {
        prior.receive_tone_family() != rx || prior.rx_ctcss_source != settings.rx_ctcss_source
    });
    if external && new_external && !hardware.selected.capabilities.external_ctcss {
        return Err(Fault::Invalid);
    }
    let signaling = tx != ToneFamily::None;
    let [
        mut rx_audio,
        mut rx_signaling,
        mut tx_signaling,
        mut tx_audio,
    ] = radio_settings(settings, hardware, radioless);
    if let Some(initial) = initial {
        let [
            prior_rx_audio,
            prior_rx_signaling,
            prior_tx_signaling,
            prior_tx_audio,
        ] = radio_settings(initial, hardware, radioless);
        changed_fields(&mut rx_audio, &prior_rx_audio);
        changed_fields(&mut rx_signaling, &prior_rx_signaling);
        changed_fields(&mut tx_signaling, &prior_tx_signaling);
        changed_fields(&mut tx_audio, &prior_tx_audio);

        if settings.cos_source == radio::CosSource::Hardware
            && initial.cos_pin.is_some()
            && settings.cos_pin.is_none()
        {
            rx_signaling["squelch"]["pin"] = json!([]);
        }
        if initial.ptt_pin.is_some() && settings.ptt_pin.is_none() {
            tx_signaling["ptt"]["pin"] = json!([]);
        }
        // The shared wizard slider belongs to the selected encoder, not the other family's saved level.
        for (family, key) in [(ToneFamily::Ctcss, "ctcss"), (ToneFamily::Dcs, "dcs")] {
            if tx != family {
                if let Some(fields) = tx_signaling.get_mut(key).and_then(Value::as_object_mut) {
                    fields.remove("level_dbfs");
                    if fields.is_empty() {
                        tx_signaling
                            .as_object_mut()
                            .expect("TX signaling object")
                            .remove(key);
                    }
                }
            } else if tx != initial.transmit_tone_family() {
                tx_signaling[key]["level_dbfs"] = json!(settings.tx_signaling_level_dbfs);
            }
        }
    } else {
        let binding = graph.slot(scope, Kind::TxSignaling).ok_or(Fault::Storage)?;
        let defaults = graph.section_fields(binding)?;
        if let Some(Value::Object(ptt)) = defaults.get("ptt") {
            let mut fields = ptt.clone();
            overlay(&mut fields, object(tx_signaling["ptt"].clone()));
            tx_signaling["ptt"] = Value::Object(fields);
        }
        // Slope from the 3 kHz reference. Leave 0.6 kHz for signaling when it is enabled.
        let peak_khz = if signaling { 4.4_f64 } else { 5.0_f64 };
        let ceiling = if radioless {
            -1.0
        } else {
            -10.5 + 20.0 * (peak_khz / 3.0).log10()
        };
        tx_audio["processing"] = json!({"peak_limiter":{"enabled":true,"ceiling_dbfs":ceiling}});
    }
    if initial.is_none_or(|prior| prior.tone_output != settings.tone_output) {
        let playback_channels = hardware
            .selected
            .audio
            .as_ref()
            .map(|pair| pair.playback_channels);
        let (a, b) = transmit_routes(playback_channels, settings.tone_output, signaling)?;
        tx_audio["output_a_assignment"] = json!(a);
        tx_audio["output_b_assignment"] = json!(b);
    } else if signaling
        && matches!(
            settings.tone_output,
            radio::ToneOutput::Shared | radio::ToneOutput::SharedB
        )
        && let Some(saved) =
            saved.filter(|saved| saved.settings.transmit_tone_family() == ToneFamily::None)
    {
        // Shared signaling follows whichever physical lanes currently carry voice.
        for (key, route) in ["output_a_assignment", "output_b_assignment"]
            .into_iter()
            .zip(saved.transmit_routes)
        {
            if route == OutputRoute::Voice {
                tx_audio[key] = json!(OutputRoute::Composite.as_str());
            }
        }
    }
    for (kind, fields) in [
        (Kind::RxAudio, rx_audio),
        (Kind::RxSignaling, rx_signaling),
        (Kind::TxSignaling, tx_signaling),
        (Kind::TxAudio, tx_audio),
    ] {
        section(graph, scope, kind, fields, existing)?;
    }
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
        initial: Option<&ExistingSettings>,
    ) -> Result<RadioPortProfile, Fault> {
        let guard = self.store.files.try_edit().map_err(lock_error)?;
        let store = Transaction::new(&guard, self.store.limits);
        let selection = store.inspect()?;
        if selection.state.desired.revision.as_str() != revision {
            return Err(Fault::Conflict);
        }
        let mut graph = Graph::selected(&selection.desired);
        stage_sections(&mut graph, id, settings, hardware, initial)?;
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
        let mut profile = prepared
            .runtime()
            .radio
            .port(id)
            .cloned()
            .ok_or(Fault::Invalid)?;
        if initial.is_some() {
            // The temporary owner uses the observed PCM endpoint. Keep the saved selector and wiring.
            use rpt_advanced_core::config::resources::profiles::radio::{
                DeviceSelection, SignalSource,
            };
            let audio = &mut profile.settings.interface.audio;
            audio.selection = DeviceSelection::Exact;
            audio
                .device_identifier
                .clone_from(&hardware.selected.device_identifier);
            audio.usb_serial = hardware.selected.serial.clone().unwrap_or_default();
            if let Some(pair) = &hardware.selected.audio {
                audio.input_device_channels = pair.capture_channels;
                audio.output_device_channels = pair.playback_channels;
            }
            if hardware
                .selected
                .selected_preset
                .is_some_and(radio::PresetId::radioless)
            {
                let ptt = &mut profile.settings.signals.tx.ptt;
                ptt.source = SignalSource::NoActuator;
                ptt.pins.clear();
            }
        }
        Ok(profile)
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
            "lease_seconds":remaining,"save_state":lease.save.status(),"saved":saved,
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
                "multiport":Self::commissioning_multiport(&snapshot)?,
                "port_modes":[radio::Mode::Simplex,radio::Mode::SimplexRepeater,radio::Mode::Repeater],"_links":links}),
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
                        .binding(Scope::Port(lease.port), Kind::Metadata)
                        .is_some()
            }) {
                lease.save = Save::Saved(self.commissioning_receipt(lease.port, revision));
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
        // The coordinator checks the route's methods and serves GET before queuing writes.
        if route.target == Target::Commissioning {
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
        let needs_owner = matches!(
            command,
            Command::Settings { .. } | Command::Measure { .. } | Command::Test { .. }
        );
        if !lease.open && needs_owner {
            let profile = self.compile_commissioning(
                lease.port,
                &lease.revision,
                &lease.reading.settings,
                &lease.hardware,
                lease.initial_settings.as_ref(),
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
        let mut tx_signaling_level_explicit = lease.tx_signaling_level_explicit;
        let (input, candidate) = match command {
            Command::ReadSa818 { ref device } | Command::UseSa818 { ref device } => {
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
            Command::ProgramSa818 { channel } => {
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
                    Some(self.compile_commissioning(
                        lease.port,
                        &lease.revision,
                        &settings,
                        &lease.hardware,
                        lease.initial_settings.as_ref(),
                    )?)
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
            Command::Save {} => {
                drop(book);
                return self.save_commissioning(id, route);
            }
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
                        lease.port,
                        &lease.revision,
                        &next,
                        &lease.hardware,
                        lease.initial_settings.as_ref(),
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
        };
        if lease.open {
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
        let existing = if let Selection::Existing { existing_port } = &selection {
            let domain = snapshot
                .views
                .result
                .as_ref()
                .map_err(|fault| *fault)?
                .runtime();
            Some(domain.radio.port(*existing_port).ok_or(Fault::Missing)?)
        } else {
            None
        };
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
        let port = existing.map_or(id, |profile| profile.id);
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
        let initial_settings = existing.map(|saved| seed_existing(&mut settings, saved));
        let profile = self.compile_commissioning(
            port,
            &snapshot.revision,
            &settings,
            &hardware,
            initial_settings.as_ref(),
        )?;
        let reading = self.runtime.commissioning_open(
            id,
            &hardware,
            &settings,
            &snapshot.revision,
            &profile,
        )?;
        let lease = Lease {
            principal: principal.clone(),
            port,
            hardware,
            reading,
            initial_settings,
            revision: snapshot.revision.clone(),
            until: Instant::now() + LIFETIME,
            version: 0,
            open: true,
            save: Save::Idle,
            set_site_mode,
            tx_signaling_level_explicit: existing.is_some(),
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
        selected.require_available_storage()?;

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
        // set_site_mode already checked that this desired revision had no ports.
        if lease.set_site_mode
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
        let port = lease.port;
        stage_sections(
            &mut graph,
            port,
            &lease.reading.settings,
            &lease.hardware,
            lease.initial_settings.as_ref(),
        )?;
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

        let mut attempted_monitor = None;
        let prepared = self.publish_graph(
            (&transaction, &selected),
            (&graph, &manifest),
            &[],
            &progress,
            zone.as_deref(),
            || {
                if let Some(channel) = &monitor_baseline {
                    attempted_monitor = Some(channel);
                    self.runtime
                        .commissioning_retune_sa818(&channel.monitor())
                        .map_err(|_| TransactionError::Conflict)?;
                }
                Ok(())
            },
        );
        let restore_failed = attempted_monitor.is_some_and(|channel| {
            prepared.is_err()
                && transaction
                    .inspect()
                    .is_ok_and(|state| state.state.desired.revision.as_str() == snapshot.revision)
                && self.runtime.commissioning_retune_sa818(channel).is_err()
        });
        drop(guard);
        #[cfg(test)]
        if prepared.is_ok() {
            self.runtime.after_publication();
        }
        let receipt = self.commissioning_receipt(port, &revision.to_string());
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
        self.expire_commissioning_at(all, Instant::now());
    }

    fn expire_commissioning_at(&self, all: bool, now: Instant) {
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
    if lease.save.expired(lease.until, Instant::now()) {
        return Err(Fault::Gone);
    }
    Ok(lease)
}

#[cfg(test)]
impl<R: Runtime> Coordinator<R> {
    pub(crate) fn fixture_expire_commissioning_at(&self, now: Instant) {
        self.backend.expire_commissioning_at(false, now);
    }

    pub(crate) fn fixture_check_disconnected_commissioning_request(&self, req: &AdmittedRequest) {
        assert!(self.backend.runtime.supports_commissioning());
        assert!(!req.connection.is_alive());
        assert!(matches!(
            self.backend.require_commissioning(req),
            Err(Fault::Unavailable)
        ));
    }
}

#[cfg(test)]
pub(super) fn fixture_hardware() -> PortHardware {
    PortHardware {
        sa818_restore: None,
        selected: radio::Interface {
            id: "usb:1-1".into(),
            label: "Fixture".into(),
            available: true,
            device_identifier: "1-1".into(),
            serial: None,
            location: None,
            audio: None,
            capabilities: radio::Capabilities {
                ptt: true,
                external_ctcss: true,
                ..radio::Capabilities::default()
            },
            control_pins: Vec::new(),
            usb_identity: None,
            presets: Vec::new(),
            recommended_preset: None,
            selected_preset: None,
            control_note: None,
        },
        interface: object(json!({
            "audio": {
                "backend":"radio_interface", "device_selection":"exact", "device_identifier":"1-1",
                "input_device_channels":1, "output_device_channels":2
            },
            "gpio":{"wiring_profile":"sphusb"}
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use radio::ToneOutput::{A, B, Shared, SharedB};

    #[test]
    fn commissioning_pending_save_outlives_its_hardware_lease() {
        let expires = Instant::now();
        for (save, label, expired) in [
            (Save::Idle, "idle", true),
            (Save::Pending, "pending", false),
            (Save::Uncertain("selected".into()), "uncertain", true),
            (
                Save::Saved(json!({"desired_revision":"selected"})),
                "saved",
                true,
            ),
        ] {
            assert_eq!(save.status(), label);
            assert!(!save.expired(expires + Duration::from_secs(1), expires));
            assert_eq!(save.expired(expires, expires), expired);
        }
    }

    #[test]
    fn commissioning_expired_draft_only_reports_expiration_to_its_owner() {
        let [principal, other] = crate::management::webrtc_session::fixture_browser_principals();
        let draft = fresh().unwrap();
        let port = fresh().unwrap();
        let mut book = Book(BTreeMap::from([(
            draft,
            Lease {
                principal: principal.clone(),
                port,
                hardware: fixture_hardware(),
                reading: Reading::default(),
                initial_settings: None,
                revision: "fixture".into(),
                until: Instant::now(),
                version: 0,
                open: false,
                save: Save::Idle,
                set_site_mode: false,
                tx_signaling_level_explicit: false,
                sa818_devices: Vec::new(),
                sa818_channel: None,
                sa818_readback: Sa818Readback::Idle,
                sa818_program_uncertain: false,
            },
        )]));

        assert!(matches!(
            owned(&mut book, draft, &other),
            Err(Fault::Missing)
        ));
        assert!(matches!(
            owned(&mut book, draft, &principal),
            Err(Fault::Gone)
        ));
    }

    #[test]
    fn commissioning_changes_preserve_unspecified_nested_fields() {
        let initial = json!({
            "squelch":{"pin":["1"],"inverted":true,"level":300},
            "dtmf":{"gain_db":0.0},
            "limiter":true,
        });
        let mut changed = json!({
            "squelch":{"pin":null,"level":300},
            "dtmf":{"gain_db":0.0},
            "limiter":{"enabled":false},
            "deemphasis":{"enabled":true},
        });
        changed_fields(&mut changed, &initial);
        assert_eq!(
            changed,
            json!({
                "squelch":{"pin":null},
                "limiter":{"enabled":false},
                "deemphasis":{"enabled":true},
            })
        );
        let mut unchanged = json!(false);
        changed_fields(&mut unchanged, &initial);
        assert_eq!(unchanged, false);
        let mut saved = object(initial);
        overlay(&mut saved, object(changed));
        assert_eq!(
            Value::Object(saved),
            json!({
                "squelch":{"inverted":true,"level":300},
                "dtmf":{"gain_db":0.0},
                "limiter":{"enabled":false},
                "deemphasis":{"enabled":true},
            })
        );
    }

    #[test]
    fn commissioning_slug_uses_a_bounded_ascii_prefix() {
        let id = fresh().unwrap();
        let name = "   RÉPEATER / EAST --- 1234567890 1234567890 1234567890 tail";
        let suffix = id.to_string();
        assert_eq!(
            slug(name, id).as_str(),
            format!("r-peater-east-1234567890-1234567890-1234-{}", &suffix[..8])
        );
        assert_eq!(
            slug("  / + *  ", id).as_str(),
            format!("radio-{}", &suffix[..8])
        );
    }

    #[test]
    fn commissioning_reference_and_signaling_keep_the_same_voice_lane() {
        assert_eq!(
            transmit_routes(Some(2), SharedB, true),
            Ok(("disabled", "composite"))
        );
        assert_eq!(
            transmit_routes(Some(2), SharedB, false),
            Ok(("disabled", "voice"))
        );
        assert_eq!(transmit_routes(Some(1), SharedB, true), Err(Fault::Invalid));
        assert_eq!(
            transmit_routes(Some(2), Shared, true),
            Ok(("composite", "disabled"))
        );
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

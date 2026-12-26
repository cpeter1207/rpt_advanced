//! Build a station controller from the same checked settings as the management views.
use super::{
    Announcement, ControllerControl, ControllerSettings, CourtesySettings, Identifier,
    MessagePreparation, MorseSettings, NodeController, PreparedMedia, RuntimeError,
};
use crate::{
    composition::Composition,
    config::resources::{
        candidate::{ResourceBinding, ResourceId, ResourceKind, ResourceScope},
        generation::RuntimeConfiguration,
    },
    controller::{AutomaticTelemetrySource, Tail},
};

impl RuntimeConfiguration {
    /// Controller and peer policy for a real registered port. The internal station slot is
    /// its UUID. Only explicitly attached protocol accounts supply network settings.
    pub fn station_settings(
        &self,
        port: ResourceId,
    ) -> Result<crate::config::ResolvedNodeSettings, RuntimeError> {
        let radio = self.radio.port(port).ok_or(RuntimeError::MissingNode)?;
        let scope = self
            .scopes
            .get(&ResourceScope::Port(port))
            .ok_or(RuntimeError::MissingNode)?;
        let accounts = self.protocols.port(port).ok_or(RuntimeError::MissingNode)?;
        let asl = accounts
            .allstarlink
            .as_ref()
            .map(|profile| &profile.settings);
        Ok(crate::config::ResolvedNodeSettings {
            enabled: scope.metadata.enabled,
            full_duplex: radio.general.full_duplex(),
            dtmf_muting: scope.policy.muting,
            dtmf_gain_db: radio.signals.rx.dtmf_gain_db,
            dtmf_regeneration: scope.policy.regeneration,
            parrot_enabled: radio.general.parrot_enabled,
            squelch_delay_ms: radio.signals.rx.squelch_delay_ms.into(),
            status_snapshot_interval_ms: radio.general.status_snapshot_interval_ms.into(),
            hang_ms: radio.signals.tx.hang_ms.into(),
            ctcss_encode_on_input: radio.signals.tx.ctcss.on_input,
            ctcss_hang_ms: radio.signals.tx.ctcss.hang_ms.into(),
            transmit_timeout_ms: radio.signals.tx.timeout_ms.into(),
            kerchunk_max_ms: radio.signals.rx.kerchunk_max_ms.into(),
            telemetry_duck_db: scope.telemetry.duck_db,
            courtesy_delay_ms: scope.telemetry.courtesy_delay_ms,
            channel: port.to_string(),
            language: scope.metadata.language.clone(),
            callsign: scope.metadata.callsign.clone(),
            statpost_url: asl
                .and_then(|a| a.status_post_url.clone())
                .unwrap_or_default(),
            statpost_time: asl.map_or(0, |a| a.status_post_interval_s.into()),
            iax_registration_url: asl
                .and_then(|a| a.registration_url.clone())
                .unwrap_or_default(),
            iax_registration_interval_s: asl.map_or(0, |a| a.registration_interval_s.into()),
            iax_local_port: asl.map_or(0, |a| a.local_port),
            link_allow_nodes: asl.map(|a| a.allow_nodes.join(",")).unwrap_or_default(),
            link_deny_nodes: asl.map(|a| a.deny_nodes.join(",")).unwrap_or_default(),
            link_static_directory_file: String::new(),
            link_directory_file: asl.map(|a| a.directory_file.clone()).unwrap_or_default(),
            link_lookup_method: asl.map(|a| a.lookup_method).unwrap_or_default(),
            dtmf_admin_timeout_ms: scope.policy.admin_timeout_ms,
        })
    }

    /// Prepare one enabled registry port and register its checked recipes with this generation.
    pub fn prepare_station_controller(
        &self,
        port: ResourceId,
        generation: u64,
        mut register: impl FnMut(ResourceBinding, &str, &Composition) -> Result<usize, RuntimeError>,
    ) -> Result<(NodeController, ControllerControl), RuntimeError> {
        if generation == 0 {
            return Err(RuntimeError::Preparation);
        }
        let radio = self
            .radio
            .port(port)
            .filter(|radio| radio.metadata.enabled)
            .ok_or(RuntimeError::MissingNode)?;
        let scope = self
            .scopes
            .get(&ResourceScope::Port(port))
            .ok_or(RuntimeError::MissingNode)?;
        let telemetry = &scope.telemetry;
        let settings = ControllerSettings {
            receive_disabled: !radio.rx_audio.enabled,
            transmit_disabled: !radio.tx_audio.enabled,
            parrot_enabled: radio.general.parrot_enabled,
            parrot_unlinked_only: radio.general.parrot_unlinked_only,
            full_duplex: radio.general.full_duplex(),
            hang_ms: radio.signals.tx.hang_ms.into(),
            ctcss_encode_on_input: radio.signals.tx.ctcss.on_input,
            ctcss_hang_ms: radio.signals.tx.ctcss.hang_ms.into(),
            transmit_timeout_ms: radio.signals.tx.timeout_ms.into(),
            kerchunk_max_ms: radio.signals.rx.kerchunk_max_ms.into(),
            courtesy_delay_ms: telemetry.courtesy_delay_ms,
            activity_indicator: telemetry.activity_indicator,
            telemetry_duck_db: telemetry
                .duck_db
                .try_into()
                .map_err(|_| RuntimeError::Preparation)?,
            status_morse: MorseSettings {
                speed_wpm: telemetry
                    .morse
                    .speed_wpm
                    .try_into()
                    .map_err(|_| RuntimeError::Preparation)?,
                frequency_hz: telemetry.morse.frequency_hz as f32,
                level_db: telemetry
                    .morse
                    .level_db
                    .try_into()
                    .map_err(|_| RuntimeError::Preparation)?,
            },
        };
        let mut messages = MessagePreparation::new(generation);
        let mut automatic = Vec::new();
        let mut media_for = |kind,
                             name: &String,
                             automatic_source: Option<AutomaticTelemetrySource>|
         -> Result<Option<PreparedMedia>, RuntimeError> {
            let recipe = scope.media.recipe(kind, name);
            let (binding, _) = scope
                .media
                .members
                .get(&(kind, name.clone()))
                .ok_or(RuntimeError::Preparation)?;
            if let Some(source) = automatic_source {
                automatic.push((
                    *binding,
                    name.clone(),
                    recipe.map(|_| source),
                    scope.media.enabled(kind, name),
                ));
            }
            let Some(recipe) = recipe else {
                return Ok(None);
            };
            let index = register(*binding, name, recipe)?;
            let media = messages
                .register(index)
                .map_err(|_| RuntimeError::Preparation)?;
            Ok(Some(
                media
                    .with_playback_policy(recipe.settings_for(None).playback)
                    .with_display_text(name),
            ))
        };

        let mut identifiers = Vec::new();
        for (name, id) in &scope.media.identifiers {
            if let Some(media) = media_for(
                ResourceKind::Identifier,
                name,
                Some(AutomaticTelemetrySource::Identifier(identifiers.len())),
            )? {
                identifiers.push(Identifier {
                    media,
                    interval_ms: id.interval_ms,
                    priority: id
                        .priority
                        .try_into()
                        .map_err(|_| RuntimeError::Preparation)?,
                    first_key_only: id.first_key_only,
                    regardless_of_activity: id.regardless_of_activity,
                    polite_maximum_wait_ms: id.polite.then_some(id.polite_maximum_wait_ms),
                });
            }
        }
        let mut announcements = Vec::new();
        for (name, announcement) in &scope.media.announcements {
            if let Some(media) = media_for(
                ResourceKind::Announcement,
                name,
                Some(AutomaticTelemetrySource::Announcement(announcements.len())),
            )? {
                announcements.push(Announcement {
                    media,
                    interval_ms: announcement.interval_ms,
                });
            }
        }
        let mut courtesy = CourtesySettings::default();
        let mut phone_courtesy = None;
        let mut webrtc_courtesy = None;
        let mut silent_peers = Vec::new();
        let mut receiver_default = true;
        let mut link_default = true;
        let mut phone_default = true;
        for (name, entry) in &scope.media.courtesies {
            let media = media_for(ResourceKind::Courtesy, name, None)?;
            match entry.input.as_str() {
                "receiver" => {
                    receiver_default = false;
                    courtesy.receiver = media;
                }
                "phone" => {
                    phone_default = false;
                    phone_courtesy = media;
                }
                "webrtc" => webrtc_courtesy = media,
                _ if entry.remote_node.is_empty() => {
                    link_default = false;
                    courtesy.link = media;
                }
                _ => {
                    if let Some(media) = media {
                        courtesy.peers.push((entry.remote_node.clone(), media));
                    } else {
                        silent_peers.push(entry.remote_node.clone());
                    }
                }
            }
        }
        let mut tails = Vec::new();
        for (name, tail) in &scope.media.tails {
            if let Some(media) = media_for(
                ResourceKind::Tail,
                name,
                Some(AutomaticTelemetrySource::Tail(tails.len())),
            )? {
                tails.push(Tail {
                    media,
                    interval_ms: tail.interval_ms,
                    delay_ms: tail.delay_ms,
                });
            }
        }
        let (mut controller, mut control) =
            NodeController::new(settings, identifiers, announcements, courtesy)
                .map_err(|_| RuntimeError::Preparation)?;
        if let Some(media) = phone_courtesy {
            controller.set_phone_courtesy(media);
        }
        if let Some(media) = webrtc_courtesy {
            controller.set_webrtc_courtesy(media);
        }
        for peer in silent_peers {
            controller.set_silent_courtesy_peer(peer);
        }
        if (receiver_default || link_default || phone_default)
            && let Some((binding, recipe)) = &scope.media.default_courtesy
        {
            let index = register(*binding, "default-courtesy", recipe)?;
            let media = messages
                .register(index)
                .map_err(|_| RuntimeError::Preparation)?;
            controller.set_default_courtesy(media, receiver_default, link_default, phone_default);
        }
        controller
            .set_tails(tails)
            .map_err(|_| RuntimeError::Preparation)?;
        for (binding, name, source, enabled) in automatic {
            controller.bind_automatic_telemetry(&mut control, binding, &name, source, enabled);
        }
        control.set_message_preparation(messages);
        Ok((controller, control))
    }
}

/// Prepare controller and status on their existing generation-owned media session.
pub(in crate::runtime) fn controller(
    domain: &RuntimeConfiguration,
    port: ResourceId,
    settings: &crate::config::ResolvedNodeSettings,
    media: &dyn super::NativeMediaPreparer,
    generation: u64,
    civil: Option<crate::schedule::CivilTime>,
) -> Result<super::PreparedController, RuntimeError> {
    use crate::runtime::composition::{MessageRecipe, MessageRecipes};
    let scope = domain
        .scopes
        .get(&ResourceScope::Port(port))
        .ok_or(RuntimeError::MissingNode)?;
    let name = port.to_string();
    let mut recipes = MessageRecipes::modular(scope, &name)?;
    let (mut controller, control) =
        domain.prepare_station_controller(port, generation, |binding, _, recipe| {
            recipes.register(
                MessageRecipe::Composition(Box::new(recipe.clone())),
                recipe.settings_for(None).dtmf_id.clone(),
                &binding.id.to_string(),
            )
        })?;
    let telemetry = &scope.telemetry;
    // Built-in status and timeout media consume only the scope's renderer defaults.
    let status = super::ResolvedIdentifierSettings {
        dtmf_id: None,
        playback: Default::default(),
        delivery: Default::default(),
        content: String::new(),
        message_id: None,
        bindings: Default::default(),
        interval_ms: 0,
        priority: 0,
        first_key_only: false,
        regardless_of_activity: false,
        polite: false,
        polite_maximum_wait_ms: 0,
        sound_file: String::new(),
        speech_text: String::new(),
        speech_model: telemetry.speech.voice.clone(),
        speech_speed_percent: telemetry.speech.speed_percent,
        speech_level_db: telemetry.speech.level_db,
        morse_text: String::new(),
        morse_speed_wpm: telemetry.morse.speed_wpm,
        morse_frequency_hz: telemetry.morse.frequency_hz,
        morse_level_db: telemetry.morse.level_db,
    };
    let authority = super::OrdinaryMediaAuthority::new(port, scope.messages.clone(), generation);
    let mut station = media
        .station_for_scope(authority.clone())
        .map_err(|_| RuntimeError::Preparation)?;
    super::set_timeout_media(
        &mut controller,
        station.as_mut(),
        settings.transmit_timeout_ms,
        &status,
        &scope.messages.catalog,
        civil,
    )?;
    station.start().map_err(|_| RuntimeError::Preparation)?;
    Ok((controller, control, status, station, recipes, authority))
}

//! Owned, validated domain settings for one modular configuration generation.
use super::{
    EffectiveMetadata,
    candidate::{ResourceId, ResourceRegistry, ResourceScope},
    commands::ScopedCommands,
    events::ScopedEvents,
    profiles::{
        ResolvedProtocolPort, ResolvedProtocolProfiles,
        command_policy::ScopedCommandPolicy,
        equipment::ScopedEquipment,
        mailbox::ScopedMailboxes,
        permanent::PermanentGroups,
        public_messages::{
            ScopedMessages,
            telemetry::{PreparedTelemetry, ScopedTelemetry},
        },
        radio::{RadioSettings, ResolvedRadioProfiles},
    },
};
use crate::{
    composition::Composition,
    config::ResolvedSiteSettings,
    media::SpeechSource,
    messages::{Message, MessageArgument, MessageCatalog, MessageForms},
    runtime::{MessagePortIdentity, telemetry_speech},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    sync::Arc,
};

/// Resolvers selected together for the invoking site or one registered port.
pub struct ScopeConfiguration {
    /// Display, locale and enabled state selected through this scope's parent.
    pub metadata: EffectiveMetadata,
    /// Command language and named macro bindings.
    pub commands: ScopedCommands,
    /// Muting, regeneration and administration timing.
    pub policy: ScopedCommandPolicy,
    /// Complete public identities to match against authenticated private PINs.
    pub mailboxes: ScopedMailboxes,
    /// Installed/localized catalog and compiled named messages.
    pub messages: Arc<ScopedMessages>,
    /// Checked message recipes used by command bindings in this scope.
    pub command_messages: Arc<BTreeMap<String, Composition>>,
    /// Text-only EchoLink status recipe when configured.
    pub echo_status: Option<Composition>,
    /// Speech, Morse and controller telemetry timing for this scope.
    pub telemetry: ScopedTelemetry,
    /// Checked identifiers, announcements, courtesies, tails and playback recipes.
    pub media: PreparedTelemetry,
    /// Equipment policies and bindings, resolved in the invoking scope.
    pub equipment: ScopedEquipment,
    /// Stable route declarations resolved against actual protocol aliases.
    pub permanent: PermanentGroups,
    /// Same-namespace compiled calendar and controller-start actions.
    pub events: ScopedEvents,
}

impl ScopeConfiguration {
    /// Iterate the checked spoken messages in the same order as static prewarm.
    fn message_recipes(&self) -> impl Iterator<Item = &Composition> {
        self.messages
            .recipes
            .values()
            .chain(self.command_messages.values())
            .chain(self.equipment.alarm_messages.values())
    }

    /// Original voice selectors for built-in and configured speech on this port.
    ///
    /// Keep exact selector bytes, including relative path spelling. This inventory
    /// requires separate confirmation of the matching live port and generation.
    pub fn speech_selectors(&self) -> BTreeSet<&OsStr> {
        if !self.metadata.enabled || !matches!(self.messages.scope, ResourceScope::Port(_)) {
            return BTreeSet::new();
        }
        let recipes = self.message_recipes().chain(self.media.recipes.values());
        std::iter::once(OsStr::new(&self.telemetry.speech.voice))
            .chain(recipes.flat_map(Composition::speech_selectors))
            .filter(|selector| !selector.is_empty())
            .collect()
    }
}

/// Prepared domain data independent of the capture buffers and filesystem edit guard.
pub struct RuntimeConfiguration {
    /// Registry identities and exact port keys from this candidate.
    pub registry: ResourceRegistry,
    /// Typed settings for every actual radio and the site authoring defaults.
    pub radio: ResolvedRadioProfiles,
    /// Independently attached protocol accounts and playout policy.
    pub protocols: ResolvedProtocolProfiles,
    /// Site and port settings from the same preparation as the public projections.
    pub scopes: BTreeMap<ResourceScope, ScopeConfiguration>,
    /// Each physical site resource is acquired only by its declaring owner.
    pub acquisition: BTreeMap<ResourceScope, ResolvedSiteSettings>,
    /// Shared device settings indexed by hardware backend and exact device selector.
    pub devices: super::profiles::devices::EquipmentDevices,
}

/// Stable speech request with all contributing port scopes in original order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedSpeechPrewarm {
    /// First configured request for this cache identity, including its gain.
    pub source: SpeechSource,
    /// Registered port and its first authored gain for this identity.
    pub origins: Vec<(ResourceId, i32)>,
}

impl RuntimeConfiguration {
    /// Speech for static text and confirmed active ports' stable configured values.
    pub fn speech_prewarm(&self) -> Vec<SpeechSource> {
        self.scoped_speech_prewarm()
            .into_iter()
            .map(|item| item.source)
            .collect()
    }

    /// Resolve the same ordered static plan without losing its port provenance.
    ///
    /// These are configuration origins, not selected-runtime grants.
    pub fn scoped_speech_prewarm(&self) -> Vec<ScopedSpeechPrewarm> {
        let ports: Vec<_> = self
            .scopes
            .iter()
            .filter_map(|(scope, settings)| {
                let ResourceScope::Port(id) = scope else {
                    return None;
                };
                let port = self
                    .protocols
                    .port(*id)
                    .filter(|_| settings.metadata.enabled)?;
                Some((*id, settings, port, MessagePortIdentity::from(port)))
            })
            .collect();
        let mut speech = Vec::new();
        let mut resolved = Vec::new();
        for family in [
            "identifiers",
            "messages",
            "tails",
            "announcements",
            "courtesies",
        ] {
            for (id, scope, port, identity) in &ports {
                let catalog = &scope.messages.catalog;
                if family == "messages" {
                    for recipe in scope.message_recipes() {
                        recipe.static_speech(catalog, port, identity, &mut resolved);
                    }
                } else {
                    for ((kind, _), recipe) in &scope.media.recipes {
                        if *kind == family {
                            recipe.static_speech(catalog, port, identity, &mut resolved);
                        }
                    }
                }
                speech.extend(resolved.drain(..).map(|source| ScopedSpeechPrewarm {
                    origins: vec![(*id, source.level_db)],
                    source,
                }));
            }
        }
        // Explicit recipe voices are already accounted for. Built-in speech needs a port default.
        let speaking_ports = ports
            .iter()
            .filter(|(_, scope, _, _)| !scope.telemetry.speech.voice.is_empty());
        let mut voices = BTreeMap::<_, BTreeSet<ResourceId>>::new();
        for item in &speech {
            voices
                .entry((
                    item.source.model.as_os_str().to_owned(),
                    item.source.speed_percent,
                ))
                .or_default()
                .extend(item.origins.iter().map(|(port, _)| *port));
        }
        for (port, scope, _, _) in speaking_ports.clone() {
            voices
                .entry((
                    std::ffi::OsString::from(scope.telemetry.speech.voice.as_str()),
                    scope.telemetry.speech.speed_percent as u32,
                ))
                .or_default()
                .insert(*port);
        }
        let add_atoms = |texts: &mut dyn Iterator<Item = String>,
                         speech: &mut Vec<ScopedSpeechPrewarm>| {
            for text in texts {
                speech.extend(voices.iter().map(|((model, speed_percent), ports)| {
                    ScopedSpeechPrewarm {
                        source: SpeechSource {
                            text: text.clone(),
                            model: model.as_os_str().into(),
                            speed_percent: *speed_percent,
                            level_db: 0,
                        },
                        origins: ports.iter().map(|port| (*port, 0)).collect(),
                    }
                }));
            }
        };
        // Every active voice can assemble spoken identities before bulk localized prewarm.
        add_atoms(
            &mut ('0'..='9')
                .chain('A'..='Z')
                .map(|glyph| glyph.to_string())
                .chain(["slash", "node"].into_iter().map(str::to_owned)),
            &mut speech,
        );
        let mut add =
            |port, scope: &ScopeConfiguration, texts: &mut dyn Iterator<Item = String>| {
                let defaults = &scope.telemetry.speech;
                speech.extend(texts.filter(|text| !text.trim().is_empty()).map(|text| {
                    ScopedSpeechPrewarm {
                        source: SpeechSource {
                            text,
                            model: defaults.voice.clone().into(),
                            speed_percent: defaults.speed_percent as u32,
                            level_db: defaults.level_db as i32,
                        },
                        origins: vec![(port, defaults.level_db as i32)],
                    }
                }));
            };
        for (id, scope, port, _) in speaking_ports {
            let catalog = &scope.messages.catalog;
            add(
                *id,
                scope,
                &mut configured_link_speech(scope, port).into_iter(),
            );
            if let Some(radio) = self.radio.port(*id) {
                add(
                    *id,
                    scope,
                    &mut configured_remote_speech(catalog, radio).into_iter(),
                );
            }
            let names = catalog
                .named_ids()
                .filter(|id| !scope.messages.recipes.contains_key(*id));
            add(*id, scope, &mut catalog.clock_warmup().into_iter());
            add(
                *id,
                scope,
                &mut catalog
                    .voice_menu_warmup(scope.commands.language.voice_terminator())
                    .into_iter(),
            );
            add(*id, scope, &mut crate::time::clock_cardinals(catalog));
            add(
                *id,
                scope,
                &mut names.flat_map(|id| catalog.experimental_static_tts(id)),
            );
        }
        add_atoms(
            &mut (10..=59).map(|number| number.to_string()).chain(
                [
                    "60",
                    "70",
                    "80",
                    "90",
                    "zero",
                    "oh",
                    "point",
                    "minus",
                    "plus",
                    "hundred",
                    "thousand",
                    "million",
                    "billion",
                    "trillion",
                    "quadrillion",
                    "quintillion",
                    "o'clock",
                    "hours",
                    "and",
                    "second",
                    "seconds",
                    "AM",
                    "PM",
                ]
                .into_iter()
                .map(str::to_owned),
            ),
            &mut speech,
        );
        let mut seen = BTreeMap::new();
        let mut ordered: Vec<ScopedSpeechPrewarm> = Vec::new();
        for request in speech {
            let source = &request.source;
            let key = (
                source.model.as_os_str().to_owned(),
                source.speed_percent,
                source.text.clone(),
            );
            let index = *seen.entry(key).or_insert(ordered.len());
            if let Some(existing) = ordered.get_mut(index) {
                for origin in request.origins {
                    if !existing.origins.iter().any(|(port, _)| *port == origin.0) {
                        existing.origins.push(origin);
                    }
                }
            } else {
                ordered.push(request);
            }
        }
        ordered
    }
}

fn configured_link_speech(scope: &ScopeConfiguration, port: &ResolvedProtocolPort) -> Vec<String> {
    let catalog = &scope.messages.catalog;
    let mut speech = Vec::new();
    let mut add = |message: Message<'_>, nodes: &[&str]| {
        if let Ok(forms) = catalog.format(&message) {
            speech.push(telemetry_speech(&forms.tts, nodes));
        }
    };
    for (_, group) in scope.permanent.effective.values() {
        let name = group.group_name.as_deref().unwrap_or(&group.name);
        add(Message::PriorityGroupUnavailable { group: name }, &[]);
        for peer in &group.remote_nodes {
            add(
                Message::PriorityGroupSelected { group: name, peer },
                &[peer],
            );
            add(Message::LastKeyed { peer }, &[peer]);
        }
    }
    for peer in port
        .allstarlink
        .iter()
        .flat_map(|account| account.settings.static_nodes.keys())
    {
        add(Message::LastKeyed { peer }, &[peer]);
    }
    speech
}

fn configured_remote_speech(catalog: &MessageCatalog, radio: &RadioSettings) -> Vec<String> {
    // Use the catalog's typed reply arguments, matching a real query of these rows.
    let uniform = |name: &str| {
        MessageArgument::Forms(MessageForms {
            text: name.into(),
            tts: name.into(),
            morse: name.into(),
        })
    };
    let number = |value| MessageArgument::Number(f64::from(value));
    let mut speech = Vec::new();
    let mut add = |id: &str, arguments| {
        if let Ok(forms) = catalog.format_named(id, &arguments) {
            speech.push(forms.tts);
        }
    };
    let entry = |kind: &str, selector, name: &str| {
        BTreeMap::from([
            ("catalog".into(), uniform(kind)),
            ("selector".into(), number(selector)),
            ("name".into(), uniform(name)),
        ])
    };
    for memory in &radio.memories {
        add(
            "remote-entry",
            entry("memories", memory.selector, &memory.selector.to_string()),
        );
    }
    for (name, scan) in &radio.scan_lists {
        add("remote-entry", entry("scans", scan.selector, name));
        for &member in &scan.members {
            add(
                "remote-choice",
                BTreeMap::from([
                    ("selector".into(), number(scan.selector)),
                    ("value".into(), number(member)),
                ]),
            );
        }
    }
    speech
}

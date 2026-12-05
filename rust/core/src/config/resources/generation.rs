//! Owned, validated domain settings for one modular configuration generation.
use super::{
    EffectiveMetadata,
    candidate::{ResourceRegistry, ResourceScope},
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
    messages::{Message, MessageArgument, MessageCatalog, MessageForms},
    runtime::{MessagePortIdentity, telemetry_speech},
};
use std::{collections::BTreeMap, sync::Arc};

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

impl RuntimeConfiguration {
    /// Speech for static text and confirmed active ports' stable configured values.
    pub fn speech_prewarm(&self) -> Vec<crate::media::SpeechSource> {
        use crate::media::SpeechSource;
        use std::collections::BTreeSet;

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
        for family in [
            "identifiers",
            "messages",
            "tails",
            "announcements",
            "courtesies",
        ] {
            for (_, scope, port, identity) in &ports {
                let catalog = &scope.messages.catalog;
                if family == "messages" {
                    for recipe in scope
                        .messages
                        .recipes
                        .values()
                        .chain(scope.command_messages.values())
                        .chain(scope.equipment.alarm_messages.values())
                    {
                        recipe.static_speech(catalog, port, identity, &mut speech);
                    }
                } else {
                    for ((kind, _), recipe) in &scope.media.recipes {
                        if *kind == family {
                            recipe.static_speech(catalog, port, identity, &mut speech);
                        }
                    }
                }
            }
        }
        let voices: BTreeSet<_> = speech
            .iter()
            .map(|source| (source.model.clone(), source.speed_percent))
            .chain(
                ports
                    .iter()
                    .map(|(_, scope, _, _)| scope)
                    .filter(|scope| !scope.telemetry.speech.voice.is_empty())
                    .map(|scope| {
                        (
                            scope.telemetry.speech.voice.clone().into(),
                            scope.telemetry.speech.speed_percent as u32,
                        )
                    }),
            )
            .collect();
        let add_atoms = |texts: &mut dyn Iterator<Item = String>,
                         speech: &mut Vec<SpeechSource>| {
            for text in texts {
                speech.extend(voices.iter().map(|(model, speed_percent)| SpeechSource {
                    text: text.clone(),
                    model: model.clone(),
                    speed_percent: *speed_percent,
                    level_db: 0,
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
            |scope: &ScopeConfiguration, texts: &mut dyn Iterator<Item = String>| {
                let defaults = &scope.telemetry.speech;
                if defaults.voice.is_empty() {
                    return;
                }
                speech.extend(texts.filter(|text| !text.trim().is_empty()).map(|text| {
                    SpeechSource {
                        text,
                        model: defaults.voice.clone().into(),
                        speed_percent: defaults.speed_percent as u32,
                        level_db: defaults.level_db as i32,
                    }
                }));
            };
        for (id, scope, port, _) in &ports {
            let catalog = &scope.messages.catalog;
            add(scope, &mut configured_link_speech(scope, port).into_iter());
            if let Some(radio) = self.radio.port(*id) {
                add(
                    scope,
                    &mut configured_remote_speech(catalog, radio).into_iter(),
                );
            }
            let names = catalog
                .named_ids()
                .filter(|id| !scope.messages.recipes.contains_key(*id));
            add(scope, &mut catalog.clock_warmup().into_iter());
            add(
                scope,
                &mut catalog
                    .voice_menu_warmup(scope.commands.language.voice_terminator())
                    .into_iter(),
            );
            add(scope, &mut crate::time::clock_cardinals(catalog));
            add(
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
        let mut seen = BTreeSet::new();
        speech.retain(|request| {
            seen.insert((
                request.model.clone(),
                request.speed_percent,
                request.text.clone(),
            ))
        });
        speech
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

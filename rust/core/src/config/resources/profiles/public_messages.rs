//! Prepare named JSON messages from registered authoring resources and installed Fluent catalogs.

/// Public controller telemetry consumers and render defaults.
pub mod telemetry;

use super::{
    CandidateWarning, ModularCandidate, ResourceBinding, ResourceId, ResourceKind, ResourceScope,
    normalize::{self, Fields, Rule},
};
use crate::{
    audio::ToneSequence,
    composition::{Composition, MorseRequirement, PublicMessageSource},
    config::{
        BindingSource, ResolvedMessageSettings, ResolvedMorseSettings, ResolvedSpeechSettings,
        resources::ResourceWarning,
    },
    controller::{PlaybackDestination, PlaybackPolicy, PoliteBusy, PoliteDelivery, PoliteExpiry},
    media::{MediaSource, MorseSource, SpeechSource, ToneSource, UploadedSound},
    messages::{
        MessageCatalog,
        patterns::{NativePattern, identifier},
        projection::LocalizedMessage,
    },
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use unic_langid::LanguageIdentifier;

type Object = Map<String, Value>;

const SPEECH_SPEEDS: [(&str, u64); 3] = [("slow", 75), ("medium", 100), ("fast", 125)];
const SPEECH_TIMING: Rule = Rule::Object(&[
    ("speed", Rule::Choice(&["slow", "medium", "fast"])),
    // Accept stored numeric settings at the normalizing boundary.
    ("speed_percent", Rule::Unsigned(1, 1000)),
]);

fn speech_speed_name(percent: u64) -> &'static str {
    SPEECH_SPEEDS
        .iter()
        .min_by_key(|(_, speed)| speed.abs_diff(percent))
        .expect("speech presets")
        .0
}

fn speech_speed_percent(value: &Value) -> Option<u64> {
    let name = value.as_str()?;
    SPEECH_SPEEDS
        .iter()
        .find_map(|(preset, speed)| (*preset == name).then_some(*speed))
}

fn migrate_speech_speed(fields: &mut Object) {
    if let Some(timing) = fields
        .get_mut("speech")
        .and_then(|speech| speech.get_mut("timing"))
        .and_then(Value::as_object_mut)
        && let Some(legacy) = timing.remove("speed_percent")
    {
        timing.entry("speed").or_insert_with(|| {
            Value::from(speech_speed_name(
                legacy.as_u64().expect("normalized speed"),
            ))
        });
    }
}
fn text(v: &Value) -> Option<Value> {
    v.as_str().filter(|s| !s.contains('\0')).map(Value::from)
}
fn level(v: &Value) -> Option<Value> {
    v.as_i64()
        .filter(|n| (-60..=0).contains(n))
        .map(Value::from)
}
fn pattern(v: &Value) -> Option<Value> {
    let s = v.as_str()?;
    NativePattern::parse(s).ok().map(|_| Value::from(s))
}
fn destination_name(destination: PlaybackDestination) -> &'static str {
    match destination {
        PlaybackDestination::Local => "local",
        PlaybackDestination::LocalAndLinks => "local_and_links",
        PlaybackDestination::Peers => "peers",
    }
}
fn selector(v: &Value) -> Option<Value> {
    v.as_str()
        .filter(|s| s.is_empty() || (s.len() <= 63 && crate::config::message_selector_valid(s)))
        .map(Value::from)
}
fn sequence(v: &Value) -> Option<Value> {
    v.as_str()
        .filter(|s| s.is_empty() || ToneSequence::new(s, -6).is_ok())
        .map(Value::from)
}
const FIELDS: Fields = &[
    (
        "name",
        Rule::Value(|value| {
            value
                .as_str()
                .filter(|name| !name.contains('\0') && (1..=63).contains(&name.chars().count()))
                .map(Value::from)
        }),
    ),
    ("content", Rule::Value(pattern)),
    ("file", Rule::Value(text)),
    ("file_contents", Rule::Value(text)),
    ("dtmf_id", Rule::Value(selector)),
    (
        "speech",
        Rule::Object(&[
            ("text", Rule::Value(pattern)),
            ("model", Rule::Value(text)),
            ("level_db", Rule::Value(level)),
            ("timing", SPEECH_TIMING),
        ]),
    ),
    (
        "morse",
        Rule::Object(&[
            ("text", Rule::Value(pattern)),
            ("frequency_hz", Rule::Unsigned(1, 23999)),
            ("level_db", Rule::Value(level)),
            (
                "timing",
                Rule::Object(&[("speed_wpm", Rule::Unsigned(1, 100))]),
            ),
        ]),
    ),
    (
        "tone",
        Rule::Object(&[
            ("sequence", Rule::Value(sequence)),
            ("level_db", Rule::Value(level)),
        ]),
    ),
    (
        "playback",
        Rule::Object(&[
            (
                "destination",
                Rule::Choice(&["local", "peers", "local_and_links"]),
            ),
            ("repeat", Rule::Bool),
        ]),
    ),
    (
        "polite",
        Rule::Object(&[
            (
                "timing",
                Rule::Object(&[("maximum_wait_ms", Rule::Unsigned(0, u64::MAX))]),
            ),
            ("expiry", Rule::Choice(&["skip", "morse"])),
            ("busy", Rule::Choice(&["skip", "wait"])),
        ]),
    ),
];

/// A named message could not acquire a safe effective payload, ID, selector or reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicMessageError {
    /// Scope not present in the real registry.
    MissingScope,
    /// A registered member has an invalid identity or effective payload.
    Definition(ResourceBinding),
    /// Effective Fluent catalog or installed English could not be prepared.
    Catalog,
    /// A structural dependency or media chain is unusable.
    Composition,
}

fn normalized(
    binding: ResourceBinding,
    body: &Object,
    warnings: &mut Vec<CandidateWarning>,
) -> Result<Object, PublicMessageError> {
    let mut fields = normalize::normalize_fields(
        binding,
        body.iter()
            .filter(|(k, _)| !matches!(k.as_str(), "locales" | "bindings")),
        FIELDS,
        warnings,
    );
    migrate_speech_speed(&mut fields);
    let fail = PublicMessageError::Definition(binding);
    if let Some(contents) = body.get("file_contents")
        && (body.contains_key("file")
            || contents
                .as_str()
                .and_then(UploadedSound::from_base64)
                .is_none())
    {
        return Err(fail);
    }
    if body.get("content").is_some_and(Value::is_string) && !fields.contains_key("content") {
        return Err(fail);
    }
    if let Some(raw) = body.get("bindings") {
        if let Some(map) = raw.as_object() {
            let mut accepted = Object::new();
            for (alias, v) in map {
                if !identifier(alias) {
                    return Err(fail);
                }
                let Some(source) = v.as_str().and_then(BindingSource::from_public_path) else {
                    normalize::warn(warnings, binding, "bindings");
                    continue;
                };
                if BindingSource::standard_argument(alias).is_some_and(|s| s != source) {
                    return Err(fail);
                }
                accepted.insert(alias.clone(), v.clone());
            }
            fields.insert("bindings".into(), Value::Object(accepted));
        } else {
            normalize::warn(warnings, binding, "bindings");
        }
    }
    if let Some(raw) = body.get("locales") {
        if let Some(map) = raw.as_object() {
            let mut locales = Object::new();
            for (name, v) in map {
                let Ok(lang) = name.parse::<LanguageIdentifier>() else {
                    normalize::warn(warnings, binding, "locales");
                    continue;
                };
                let canonical = lang.to_string();
                if locales.contains_key(&canonical) {
                    return Err(fail);
                }
                let Some(forms) = v.as_object() else {
                    normalize::warn(warnings, binding, "locales");
                    continue;
                };
                let mut accepted = Object::new();
                for (form, value) in forms {
                    if !matches!(form.as_str(), "text" | "tts" | "morse") {
                        warnings.push(CandidateWarning {
                            resource: binding,
                            warning: ResourceWarning::UnknownField,
                        });
                    } else if let Some(pattern) = pattern(value) {
                        accepted.insert(form.clone(), pattern);
                    } else if canonical == "en-US" {
                        return Err(fail);
                    } else {
                        normalize::warn(warnings, binding, "locales");
                    }
                }
                locales.insert(canonical, Value::Object(accepted));
            }
            fields.insert("locales".into(), Value::Object(locales));
        } else {
            normalize::warn(warnings, binding, "locales");
        }
    }
    Ok(fields)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Payload {
    Locales,
    Content,
    Media,
}

fn payload(body: &Object, binding: ResourceBinding) -> Result<Option<Payload>, PublicMessageError> {
    let mut kinds = Vec::new();
    if body.contains_key("content") {
        kinds.push(Payload::Content);
    }
    if body
        .get("locales")
        .and_then(Value::as_object)
        .is_some_and(|m| {
            m.values()
                .any(|v| v.as_object().is_some_and(|attrs| !attrs.is_empty()))
        })
    {
        kinds.push(Payload::Locales);
    }
    if body.contains_key("file")
        || body.contains_key("file_contents")
        || [("speech", "text"), ("morse", "text"), ("tone", "sequence")]
            .iter()
            .any(|(k, f)| body.get(*k).and_then(|v| v.get(*f)).is_some())
    {
        kinds.push(Payload::Media);
    }
    if kinds.len() > 1 {
        return Err(PublicMessageError::Definition(binding));
    }
    Ok(kinds.pop())
}

fn merge(base: &mut Object, overlay: &Object) {
    for (k, v) in overlay {
        match (base.get_mut(k), v) {
            (Some(Value::Object(old)), Value::Object(new)) => merge(old, new),
            _ => {
                base.insert(k.clone(), v.clone());
            }
        }
    }
}

fn replace_payload(fields: &mut Object) {
    for k in ["content", "file", "file_contents", "locales"] {
        fields.remove(k);
    }
    for (k, f) in [("speech", "text"), ("morse", "text"), ("tone", "sequence")] {
        if let Some(nested) = fields.get_mut(k).and_then(Value::as_object_mut) {
            nested.remove(f);
        }
    }
}

fn merge_message_fields(
    inherited: &mut Object,
    origin: ResourceBinding,
    authored: &Object,
    binding: ResourceBinding,
) -> Result<(), PublicMessageError> {
    if let Some(choice) = payload(authored, binding)?
        && payload(inherited, origin)?.is_some_and(|prior| choice != prior)
    {
        replace_payload(inherited);
    }
    if authored.contains_key("file_contents") {
        inherited.remove("file");
    } else if authored.contains_key("file") {
        inherited.remove("file_contents");
    }
    merge(inherited, authored);
    Ok(())
}

/// Prepared named members, their inherited bodies and one immutable playback catalog.
pub struct ScopedMessages {
    /// Exact invoking site or port for this generation.
    pub scope: ResourceScope,
    /// Recognized sparse fields on each declaring resource.
    pub local: BTreeMap<ResourceId, Object>,
    /// Effective public configuration with the nearest declaring binding by exact name.
    pub effective: BTreeMap<String, (ResourceBinding, Object)>,
    /// Checked named message recipes retaining all media owners.
    pub recipes: BTreeMap<String, Composition>,
    /// Installed and JSON-projected locale forms.
    pub catalog: Arc<MessageCatalog>,
    /// Recoverable setting warnings tied to the authoring resource.
    pub warnings: Vec<CandidateWarning>,
    owners: BTreeMap<String, Vec<ResourceBinding>>,
    definitions: Arc<BTreeMap<String, ResolvedMessageSettings>>,
    sources: BTreeMap<String, PublicMessageSource>,
    localized: BTreeMap<String, LocalizedMessage>,
    defaults: ResolvedMessageSettings,
}

fn localized(fields: &Object) -> Result<LocalizedMessage, PublicMessageError> {
    let mut message = LocalizedMessage::default();
    if let Some(bindings) = fields.get("bindings").and_then(Value::as_object) {
        for (name, path) in bindings {
            message.bindings.insert(
                name.clone(),
                BindingSource::from_public_path(path.as_str().expect("normalized path"))
                    .expect("normalized source"),
            );
        }
    }
    if let Some(locales) = fields.get("locales").and_then(Value::as_object) {
        for (locale, forms) in locales {
            let effective = message
                .locales
                .entry(locale.parse().expect("normalized locale"))
                .or_default();
            for (form, source) in forms.as_object().expect("normalized forms") {
                effective.insert(
                    form.clone(),
                    NativePattern::parse(source.as_str().expect("normalized pattern"))
                        .map_err(|_| PublicMessageError::Catalog)?,
                );
            }
        }
    }
    Ok(message)
}

fn settings(
    name: &str,
    fields: &Object,
    speech_default: &ResolvedSpeechSettings,
    morse_default: &ResolvedMorseSettings,
) -> ResolvedMessageSettings {
    let nested = |k: &str, f: &str| fields.get(k)?.get(f);
    let timing = |k: &str, f: &str| nested(k, "timing")?.get(f)?.as_u64();
    let mut speech = speech_default.clone();
    if let Some(model) = nested("speech", "model").and_then(Value::as_str) {
        speech.voice = model.to_owned();
    }
    if let Some(speed) = nested("speech", "timing")
        .and_then(|timing| timing.get("speed"))
        .and_then(speech_speed_percent)
    {
        speech.speed_percent = speed;
    }
    if let Some(level) = nested("speech", "level_db").and_then(Value::as_i64) {
        speech.level_db = level;
    }
    let mut morse = morse_default.clone();
    if let Some(hz) = nested("morse", "frequency_hz").and_then(Value::as_u64) {
        morse.frequency_hz = hz;
    }
    if let Some(speed) = timing("morse", "speed_wpm") {
        morse.speed_wpm = speed;
    }
    if let Some(level) = nested("morse", "level_db").and_then(Value::as_i64) {
        morse.level_db = level;
    }
    let nonempty = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let media = MediaSource {
        file: nonempty(fields.get("file")).map(Into::into),
        upload: fields
            .get("file_contents")
            .and_then(Value::as_str)
            .and_then(UploadedSound::from_base64),
        speech: nonempty(nested("speech", "text")).map(|text| SpeechSource {
            text,
            model: speech.voice.clone().into(),
            speed_percent: speech.speed_percent as u32,
            level_db: speech.level_db as i32,
        }),
        morse: nonempty(nested("morse", "text")).map(|text| MorseSource {
            text,
            frequency_hz: morse.frequency_hz as f32,
            speed_wpm: morse.speed_wpm as u32,
            level_db: morse.level_db as i8,
        }),
        tone: nonempty(nested("tone", "sequence")).map(|sequence| ToneSource {
            sequence,
            level_db: nested("tone", "level_db")
                .and_then(Value::as_i64)
                .unwrap_or(-6) as i8,
        }),
        ..Default::default()
    };
    ResolvedMessageSettings {
        content: fields
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        message_id: Some(name.into()),
        dtmf_id: nonempty(fields.get("dtmf_id")),
        bindings: Default::default(),
        media,
        speech_defaults: speech,
        morse_defaults: morse,
        playback: PlaybackPolicy {
            repeat_during_playback: nested("playback", "repeat")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            destination: match nested("playback", "destination").and_then(Value::as_str) {
                Some("peers") => PlaybackDestination::Peers,
                Some("local_and_links") => PlaybackDestination::LocalAndLinks,
                _ => PlaybackDestination::Local,
            },
        },
        delivery: PoliteDelivery {
            maximum_wait_ms: timing("polite", "maximum_wait_ms").unwrap_or(60_000),
            expiry: if nested("polite", "expiry").and_then(Value::as_str) == Some("morse") {
                PoliteExpiry::Morse
            } else {
                PoliteExpiry::Skip
            },
            busy: if nested("polite", "busy").and_then(Value::as_str) == Some("wait") {
                PoliteBusy::Wait
            } else {
                PoliteBusy::Skip
            },
        },
    }
}

impl ModularCandidate<'_> {
    /// Prepare every effective named member in one invoking scope using its selected installed
    /// catalog, language and typed renderer defaults. Site membership is valid with no ports.
    pub fn message_profiles(
        &self,
        scope: ResourceScope,
        catalog: MessageCatalog,
        language: &LanguageIdentifier,
        speech: &ResolvedSpeechSettings,
        morse: &ResolvedMorseSettings,
    ) -> Result<ScopedMessages, PublicMessageError> {
        let (site, port) = self
            .profile_scopes(scope)
            .ok_or(PublicMessageError::MissingScope)?;
        let mut local = BTreeMap::new();
        let mut owners = BTreeMap::<String, Vec<ResourceBinding>>::new();
        let mut warnings = Vec::new();
        let mut effective = BTreeMap::<String, (ResourceBinding, Object)>::new();
        for owner in [Some(site), port].into_iter().flatten() {
            for (binding, key) in self
                .registry()
                .members()
                .iter()
                .filter(|(b, _)| b.scope == owner && b.kind == ResourceKind::Message)
            {
                let fail = PublicMessageError::Definition(*binding);
                if !identifier(key.as_str()) {
                    return Err(fail);
                }
                let body = normalized(
                    *binding,
                    self.member_fields(binding.id).ok_or(fail)?,
                    &mut warnings,
                )?;
                let (identity, inherited) = effective
                    .entry(key.as_str().into())
                    .or_insert((*binding, Object::new()));
                merge_message_fields(inherited, *identity, &body, *binding)?;
                *identity = *binding;
                local.insert(binding.id, body);
                owners
                    .entry(key.as_str().into())
                    .or_default()
                    .push(*binding);
            }
        }
        let mut definitions = BTreeMap::new();
        let mut sources = BTreeMap::new();
        let mut locales = BTreeMap::new();
        let mut selectors = BTreeMap::new();
        for (name, (binding, fields)) in &effective {
            let fail = PublicMessageError::Definition(*binding);
            let locale = localized(fields)?;
            let mut config = settings(name, fields, speech, morse);
            config.bindings = locale.bindings.clone();
            if let Some(key) = &config.dtmf_id
                && selectors.insert(key.clone(), *binding).is_some()
            {
                return Err(fail);
            }
            let source = match payload(fields, *binding)? {
                Some(Payload::Content) => PublicMessageSource::Content(
                    NativePattern::parse(&config.content).map_err(|_| fail)?,
                ),
                Some(Payload::Media) => PublicMessageSource::Media {
                    speech: config
                        .media
                        .speech
                        .as_ref()
                        .map(|s| NativePattern::parse(&s.text))
                        .transpose()
                        .map_err(|_| fail)?,
                    morse: config
                        .media
                        .morse
                        .as_ref()
                        .map(|m| NativePattern::parse(&m.text))
                        .transpose()
                        .map_err(|_| fail)?,
                },
                Some(Payload::Locales) | None => {
                    locales.insert(name.clone(), locale);
                    PublicMessageSource::Localized
                }
            };
            definitions.insert(name.clone(), config);
            sources.insert(name.clone(), source);
        }
        let media = sources
            .iter()
            .filter(|(_, source)| !matches!(source, PublicMessageSource::Localized))
            .map(|(key, _)| key.clone())
            .collect::<BTreeSet<_>>();
        let mut previous = BTreeMap::new();
        if port.is_some() {
            for (name, history) in &owners {
                let parent = history[0];
                if parent.scope == site
                    && matches!(
                        payload(&local[&parent.id], parent)?,
                        Some(Payload::Locales) | None
                    )
                {
                    previous.insert(name.clone(), localized(&local[&parent.id])?);
                }
            }
        }
        let (catalog, bindings, rejected) = catalog
            .project_message_sources(language, &locales, &media, &previous)
            .map_err(|_| PublicMessageError::Catalog)?;
        for item in rejected {
            let language = item.language.to_string();
            let path = |fields: &Object| {
                fields
                    .get("locales")?
                    .get(&language)?
                    .get(&item.form)
                    .cloned()
            };
            let history = &owners[&item.name];
            let author = history
                .iter()
                .rev()
                .find(|b| path(&local[&b.id]).is_some())
                .expect("authored locale");
            normalize::warn(&mut warnings, *author, "locales");
            let replacement = if item.inherited {
                history.first().and_then(|b| path(&local[&b.id]))
            } else {
                None
            };
            let change = |fields: &mut Object, value: Option<Value>| {
                // Rejections name an authored form in the normalized message maps.
                let translations = fields["locales"][&language]
                    .as_object_mut()
                    .expect("registered locale");
                if let Some(value) = value {
                    translations.insert(item.form.clone(), value);
                } else {
                    translations.remove(&item.form);
                }
            };
            change(
                &mut effective.get_mut(&item.name).expect("registered message").1,
                replacement,
            );
            if author.scope == scope {
                change(local.get_mut(&author.id).expect("local message"), None);
            }
        }
        for id in catalog.named_ids() {
            if !definitions.contains_key(id) {
                definitions.insert(id.into(), settings(id, &Object::new(), speech, morse));
                sources.insert(id.into(), PublicMessageSource::Localized);
            }
        }
        for (id, aliases) in bindings {
            if let Some(definition) = definitions.get_mut(&id) {
                definition.bindings = aliases;
            }
        }
        let definitions = Arc::new(definitions);
        let mut recipes = BTreeMap::new();
        for name in effective.keys() {
            let source = &sources[name];
            let recipe = Composition::compile_public(
                definitions[name].clone(),
                source,
                definitions.clone(),
                &sources,
                &locales,
                &catalog,
                MorseRequirement::Required,
            )
            .map_err(|_| PublicMessageError::Composition)?;
            recipes.insert(name.clone(), recipe);
        }
        for (name, (_, fields)) in &mut effective {
            let s = &definitions[name];
            merge(fields,json!({
                "playback":{"repeat":s.playback.repeat_during_playback,"destination":destination_name(s.playback.destination)},
                "polite":{"timing":{"maximum_wait_ms":s.delivery.maximum_wait_ms},"expiry":match s.delivery.expiry {PoliteExpiry::Skip=>"skip",PoliteExpiry::Morse=>"morse"},"busy":match s.delivery.busy {PoliteBusy::Skip=>"skip",PoliteBusy::Wait=>"wait"}},
                "speech":{"model":s.speech_defaults.voice,"level_db":s.speech_defaults.level_db,"timing":{"speed":speech_speed_name(s.speech_defaults.speed_percent)}},
                "morse":{"frequency_hz":s.morse_defaults.frequency_hz,"level_db":s.morse_defaults.level_db,"timing":{"speed_wpm":s.morse_defaults.speed_wpm}}
            }).as_object().expect("canonical message fields"));
        }
        let mut defaults = settings("", &Object::new(), speech, morse);
        defaults.message_id = None;
        Ok(ScopedMessages {
            scope,
            local,
            effective,
            recipes,
            catalog: Arc::new(catalog),
            warnings,
            owners,
            definitions,
            sources,
            localized: locales,
            defaults,
        })
    }
}

impl ScopedMessages {
    /// Effective uploaded Message Part files for native admission.
    pub fn uploaded_sounds(&self) -> impl Iterator<Item = &UploadedSound> {
        self.definitions
            .values()
            .filter_map(|message| message.media.upload.as_ref())
    }

    /// Effective renderer settings used by built-in status messages in this scope.
    pub fn renderer_defaults(&self) -> &ResolvedMessageSettings {
        &self.defaults
    }

    /// Source binding for a normalized effective leaf, including inherited locale attributes.
    pub fn source(&self, name: &str, path: &[&str]) -> Option<ResourceBinding> {
        fn has(fields: &Object, path: &[&str]) -> bool {
            let Some((first, rest)) = path.split_first() else {
                return false;
            };
            fields
                .get(*first)
                .and_then(|v| rest.iter().try_fold(v, |value, k| value.get(*k)))
                .is_some()
        }
        has(&self.effective.get(name)?.1, path).then_some(())?;
        self.owners
            .get(name)?
            .iter()
            .rev()
            .find(|b| {
                self.local
                    .get(&b.id)
                    .is_some_and(|fields| has(fields, path))
            })
            .copied()
    }

    /// Prepare unique fixed macro and mapping messages before admitting the command generation.
    pub fn command_messages(
        &self,
        commands: &crate::config::resources::commands::ScopedCommands,
    ) -> Result<BTreeMap<String, Composition>, PublicMessageError> {
        if commands.scope != self.scope {
            return Err(PublicMessageError::MissingScope);
        }
        let mut checked = BTreeMap::new();
        for action in commands.language.static_actions() {
            if let crate::command_language::Action::Message(content, _) = action
                && !checked.contains_key(content)
            {
                checked.insert(
                    content.clone(),
                    self.compile_inline(content, MorseRequirement::Optional)?,
                );
            }
        }
        Ok(checked)
    }

    /// Prepare an inline macro, alarm or label with the port's shared renderer defaults.
    pub fn compile_inline(
        &self,
        content: &str,
        morse: MorseRequirement,
    ) -> Result<Composition, PublicMessageError> {
        let mut settings = self.defaults.clone();
        settings.content = content.into();
        self.compile_consumer(settings, morse)
    }

    /// Prepare a protocol status or sensor label for a text-only consumer.
    pub fn compile_text_only(&self, content: &str) -> Result<Composition, PublicMessageError> {
        self.compile_inline(content, MorseRequirement::TextOnly)
    }
    /// Prepare a one-string consumer using this effective namespace and its checked compositor.
    pub fn compile_consumer(
        &self,
        settings: ResolvedMessageSettings,
        morse: MorseRequirement,
    ) -> Result<Composition, PublicMessageError> {
        let pattern =
            NativePattern::parse(&settings.content).map_err(|_| PublicMessageError::Composition)?;
        Composition::compile_public(
            settings,
            &PublicMessageSource::Content(pattern),
            self.definitions.clone(),
            &self.sources,
            &self.localized,
            &self.catalog,
            morse,
        )
        .map_err(|_| PublicMessageError::Composition)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composition::Segment;
    use crate::config::resources::{
        PortKey,
        candidate::{CapturedResource, ResourceRegistry},
    };
    use serde_json::json;

    #[test]
    fn named_registry_carries_media_and_native_forms_through_the_existing_compiler() {
        let id = |n: u8| {
            format!("929e52be-6854-4c46-85f2-{n:012}")
                .parse::<ResourceId>()
                .unwrap()
        };
        let site = ResourceScope::Site(id(1));
        let port = ResourceScope::Port(id(2));
        let b = |n, scope, kind| ResourceBinding {
            id: id(n),
            scope,
            kind,
        };
        let rows = [
            (
                b(1, site, ResourceKind::Metadata),
                None,
                json!({"name":"site","inherit_from":null}),
            ),
            (
                b(2, port, ResourceKind::Metadata),
                None,
                json!({"name":"port","inherit_from":"site"}),
            ),
            (
                b(3, site, ResourceKind::Message),
                Some("tone"),
                json!({"tone":{"sequence":"440/30"}}),
            ),
            (
                b(4, site, ResourceKind::Message),
                Some("greeting-part"),
                json!({"name":"Greeting","locales":{"en-US":{"text":"Hello { $node-name }","tts":"Hello { $node-name }","morse":"HI"}}}),
            ),
            (
                b(5, site, ResourceKind::Message),
                Some("announce"),
                json!({"content":"{ tone } { greeting-part } { no-links }","dtmf_id":"9"}),
            ),
            (
                b(6, port, ResourceKind::Message),
                Some("greeting-part"),
                json!({"name":"Localized greeting","locales":{"fr":{"tts":"Salut { $node-name }"}}}),
            ),
            (
                b(7, site, ResourceKind::Macro),
                Some("play"),
                json!({"actions":[
                    {"action":"message","message":"{ announce }","destination":"local"},
                    {"action":"message","message":"{ announce }","destination":"peers"}
                ]}),
            ),
            (
                b(8, site, ResourceKind::Message),
                Some("part"),
                json!({"locales":{"en-US":{"text":"PART","tts":"Part","morse":"PART"},"fr":{"text":"COURT"}}}),
            ),
            (
                b(9, site, ResourceKind::Message),
                Some("notice"),
                json!({"locales":{"en-US":{"text":"English","tts":"notice","morse":"EN"},"fr":{"text":"{ part.text }"}}}),
            ),
            (
                b(10, port, ResourceKind::Message),
                Some("notice"),
                json!({"locales":{"fr":{"text":"LONG { $node-name }"}}}),
            ),
            (
                b(11, site, ResourceKind::Message),
                Some("bulletin"),
                json!({"locales":{"en-US":{"text":"Local bulletin","tts":"English bulletin","morse":"NEWS"},
                                  "fr":{"text":"Bulletin local"}},
                       "morse":{"frequency_hz":720,"timing":{"speed_wpm":22}},
                       "polite":{"busy":"wait","expiry":"morse"}}),
            ),
            (
                b(12, port, ResourceKind::Message),
                Some("bulletin"),
                json!({"locales":{"fr":{"text":"{ missing-part.text }","tts":"{ missing-part.tts }"}}}),
            ),
        ];
        let members = rows
            .iter()
            .filter_map(|(b, k, _)| k.map(|k| (*b, PortKey::new(k))))
            .collect::<Vec<_>>();
        let registry =
            ResourceRegistry::with_members(id(1), &[(id(2), PortKey::new("local"))], &[], &members)
                .unwrap();
        let docs = rows
            .iter()
            .map(|(b, key, fields)| {
                let mut envelope =
                    json!({"id":b.id.to_string(),"kind":b.kind.as_str(),"configuration":fields});
                if let Some(key) = key {
                    envelope["key"] = json!(key);
                }
                (*b, serde_json::to_vec(&envelope).unwrap())
            })
            .collect::<Vec<_>>();
        let captures = docs
            .iter()
            .map(|(b, json)| CapturedResource { binding: *b, json })
            .collect::<Vec<_>>();
        let candidate = ModularCandidate::assemble(&registry, &captures).unwrap();
        let speech = ResolvedSpeechSettings {
            voice: "voice".into(),
            speed_percent: 100,
            level_db: -11,
        };
        let morse = ResolvedMorseSettings {
            frequency_hz: 800,
            speed_wpm: 31,
            level_db: -17,
        };
        let catalog = MessageCatalog::from_sources(
            "en-US",
            include_str!("../../../../../../messages/en-US.ftl"),
            None,
        )
        .unwrap();
        let scoped = candidate
            .message_profiles(port, catalog, &"fr".parse().unwrap(), &speech, &morse)
            .unwrap();
        let commands = candidate.command_language(port).unwrap();
        assert!(
            scoped
                .command_messages(&commands)
                .unwrap()
                .contains_key("{ announce }")
        );
        assert!(
            scoped
                .command_messages(&candidate.command_language(site).unwrap())
                .is_err()
        );
        assert!(scoped.compile_text_only("{ tone }").is_err());
        let name = crate::messages::MessageArgument::Forms(crate::messages::MessageForms {
            text: "Z".repeat(126),
            tts: "Z".into(),
            morse: "Z".into(),
        });
        assert_eq!(
            scoped
                .catalog
                .format_named("notice", &BTreeMap::from([("node-name".into(), name)]))
                .unwrap()
                .text,
            "COURT"
        );
        assert!(scoped.compile_text_only("Ã¤Â½Â Ã¥Â¥Â½").is_ok());
        assert!(
            scoped
                .compile_inline("{ site-time }", MorseRequirement::Optional)
                .is_ok()
        );
        assert_eq!(scoped.recipes["announce"].segments().len(), 3);
        assert!(
            matches!(&scoped.recipes["announce"].segments()[0],Segment::FluentMedia{owner:Some(name),..} if name=="tone")
        );
        assert_eq!(scoped.effective["greeting-part"].0.id, id(6));
        assert_eq!(scoped.local[&id(4)]["name"], "Greeting");
        assert_eq!(scoped.local[&id(6)]["name"], "Localized greeting");
        let (_, greeting) = &scoped.effective["greeting-part"];
        assert_eq!(greeting["name"], "Localized greeting");
        assert_eq!(greeting["speech"]["model"], "voice");
        assert_eq!(greeting["speech"]["level_db"], -11);
        assert_eq!(greeting["morse"]["level_db"], -17);
        assert_eq!(greeting["morse"]["timing"]["speed_wpm"], 31);
        assert_eq!(
            scoped.definitions["greeting-part"].message_id.as_deref(),
            Some("greeting-part")
        );
        assert_eq!(
            scoped.local[&id(6)]["locales"].as_object().unwrap().len(),
            1
        );
        assert!(
            scoped.effective["greeting-part"].1["locales"]
                .get("en-US")
                .is_some()
        );
        let bulletin = scoped
            .catalog
            .format_named("bulletin", &BTreeMap::new())
            .unwrap();
        assert_eq!(bulletin.text, "Bulletin local");
        assert_eq!(bulletin.tts, "English bulletin");
        assert_eq!(
            scoped.effective["bulletin"].1["locales"]["fr"],
            json!({"text":"Bulletin local"})
        );
        assert_eq!(scoped.local[&id(12)]["locales"]["fr"], json!({}));
        assert_eq!(
            scoped
                .source("bulletin", &["locales", "fr", "text"])
                .map(|b| b.id),
            Some(id(11))
        );
        assert!(
            scoped
                .source("bulletin", &["locales", "fr", "tts"])
                .is_none()
        );
        assert!(scoped.source("bulletin", &[]).is_none());
        assert!(
            scoped
                .warnings
                .iter()
                .any(|warning| warning.resource.id == id(12))
        );
        let settings = &scoped.definitions["bulletin"];
        assert_eq!(settings.morse_defaults.frequency_hz, 720);
        assert_eq!(settings.morse_defaults.speed_wpm, 22);
        assert!(matches!(settings.delivery.busy, PoliteBusy::Wait));
        assert!(matches!(settings.delivery.expiry, PoliteExpiry::Morse));
    }

    #[test]
    fn optional_message_fields_warn_but_required_content_cannot_be_ambiguous() {
        let id: ResourceId = "929e52be-6854-4c46-85f2-000000000013".parse().unwrap();
        let binding = ResourceBinding {
            id,
            scope: ResourceScope::Site(id),
            kind: ResourceKind::Message,
        };
        for invalid in [
            json!({"bindings":{"invalid alias":"sensor:temperature"}}),
            json!({"bindings":{"node-name":"sensor:temperature"}}),
            json!({"locales":{"en-US":{"text":42}}}),
            json!({"locales":{"EN-us":{"text":"one"},"en-US":{"text":"two"}}}),
        ] {
            assert_eq!(
                normalized(binding, invalid.as_object().unwrap(), &mut Vec::new()),
                Err(PublicMessageError::Definition(binding))
            );
        }

        let mut warnings = Vec::new();
        let optional = json!({"bindings":{"readout":"sensor:temperature","missing":"unknown:temperature"},
            "locales":{"en-US":{"text":"English"},"fr":{"text":42,"custom":"ignored"},"de":7,"bad locale":{}}});
        let accepted = normalized(binding, optional.as_object().unwrap(), &mut warnings).unwrap();
        assert_eq!(
            accepted["bindings"],
            json!({"readout":"sensor:temperature"})
        );
        assert_eq!(
            accepted["locales"],
            json!({"en-US":{"text":"English"},"fr":{}})
        );
        assert_eq!(warnings.len(), 5);
        assert!(warnings.iter().all(|warning| warning.resource == binding));

        let mut warnings = Vec::new();
        let malformed = json!({"bindings":[],"locales":true});
        let accepted = normalized(binding, malformed.as_object().unwrap(), &mut warnings).unwrap();
        assert!(accepted.is_empty());
        assert_eq!(warnings.len(), 2);
    }

    const WAVE: &str = "UklGRigAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YQQAAAAQAPD/";

    #[test]
    fn changing_the_named_payload_preserves_renderer_settings_and_prewarms_only_effective_speech() {
        use crate::station_fixture::{PORT, SITE, configuration};
        let runtime = configuration(
            &[(PORT, "ridge")],
            &[
                (
                    SITE,
                    ResourceKind::TelemetrySettings,
                    "",
                    json!({
                        "speech":{"voice":"station.onnx","timing":{"speed":"fast"},"level_db":-10},
                        "morse":{"frequency_hz":690,"timing":{"speed_wpm":23},"level_db":-20}
                    }),
                ),
                (
                    SITE,
                    ResourceKind::Message,
                    "bulletin",
                    json!({
                        "file":"/sounds/retired.wav",
                        "speech":{"text":"Retired bulletin.","model":"bulletin.onnx",
                                  "timing":{"speed_percent":83},"level_db":-12},
                        "morse":{"text":"OLD","frequency_hz":720,"timing":{"speed_wpm":16},"level_db":-8},
                        "tone":{"sequence":"440/10","level_db":-9},
                        "playback":{"destination":"peers","repeat":false},
                        "polite":{"timing":{"maximum_wait_ms":4321},"expiry":"morse","busy":"wait"}
                    }),
                ),
                (
                    PORT,
                    ResourceKind::Message,
                    "bulletin",
                    json!({ "content":"Updated bulletin." }),
                ),
                (
                    SITE,
                    ResourceKind::Message,
                    "alert",
                    json!({
                        "locales":{"en-US":{"text":"Old alert","tts":"Retired alert.","morse":"ALERT"}},
                        "tone":{"level_db":-19}
                    }),
                ),
                (
                    PORT,
                    ResourceKind::Message,
                    "alert",
                    json!({"tone":{"sequence":"660/10"},"playback":{"destination":"local_and_links"}}),
                ),
                (
                    PORT,
                    ResourceKind::Message,
                    "standard",
                    json!({"content":"Default bulletin."}),
                ),
                (
                    PORT,
                    ResourceKind::Message,
                    "explicit",
                    json!({"content":"Explicit bulletin.","speech":{"timing":{"speed":"fast","speed_percent":83}}}),
                ),
            ],
        );

        let site_scope = ResourceScope::Site(SITE.parse().unwrap());
        let port_scope = ResourceScope::Port(PORT.parse().unwrap());
        let site = &runtime.scopes[&site_scope].messages;
        let port = &runtime.scopes[&port_scope].messages;
        assert_eq!(
            site.definitions["bulletin"]
                .media
                .speech
                .as_ref()
                .unwrap()
                .text,
            "Retired bulletin."
        );
        assert_eq!(
            site.catalog
                .format_named("alert", &BTreeMap::new())
                .unwrap()
                .tts,
            "Retired alert."
        );

        let bulletin = &port.definitions["bulletin"];
        assert_eq!(bulletin.media, MediaSource::default());
        assert_eq!(
            bulletin.speech_defaults,
            ResolvedSpeechSettings {
                voice: "bulletin.onnx".into(),
                speed_percent: 75,
                level_db: -12,
            }
        );
        assert_eq!(
            bulletin.morse_defaults,
            ResolvedMorseSettings {
                frequency_hz: 720,
                speed_wpm: 16,
                level_db: -8,
            }
        );
        assert_eq!(bulletin.playback.destination, PlaybackDestination::Peers);
        assert!(!bulletin.playback.repeat_during_playback);
        assert_eq!(bulletin.delivery.maximum_wait_ms, 4321);
        assert_eq!(bulletin.delivery.expiry, PoliteExpiry::Morse);
        assert_eq!(bulletin.delivery.busy, PoliteBusy::Wait);
        let fields = &port.effective["bulletin"].1;
        assert_eq!(fields["speech"]["timing"], json!({"speed":"slow"}));
        assert_eq!(fields["tone"], json!({"level_db":-9}));
        assert_eq!(
            port.source("bulletin", &["speech", "timing", "speed"])
                .unwrap()
                .scope,
            site_scope
        );
        assert_eq!(
            port.source("bulletin", &["content"]).unwrap().scope,
            port_scope
        );
        assert!(port.source("bulletin", &["speech", "text"]).is_none());

        let alert = &port.definitions["alert"];
        assert_eq!(alert.media.tone.as_ref().unwrap().level_db, -19);
        assert_eq!(
            alert.playback.destination,
            PlaybackDestination::LocalAndLinks
        );
        assert!(port.effective["alert"].1.get("locales").is_none());
        assert!(matches!(
            port.recipes["alert"].segments(),
            [Segment::FluentMedia {
                speech: None,
                morse: None,
                ..
            }]
        ));

        assert_eq!(
            port.compile_text_only("{ alert }").err(),
            Some(PublicMessageError::Composition)
        );

        let defaults = port.renderer_defaults();
        assert!(defaults.message_id.is_none());
        assert_eq!(
            defaults.speech_defaults,
            port.definitions["standard"].speech_defaults
        );
        assert_eq!(
            defaults.morse_defaults,
            port.definitions["standard"].morse_defaults
        );
        assert_eq!(
            defaults.morse_defaults,
            ResolvedMorseSettings {
                frequency_hz: 690,
                speed_wpm: 23,
                level_db: -20,
            }
        );
        let prewarm = runtime.speech_prewarm();
        for (text, model, speed_percent, level_db) in [
            ("Updated bulletin.", "bulletin.onnx", 75, -12),
            ("Default bulletin.", "station.onnx", 125, -10),
            ("Explicit bulletin.", "station.onnx", 125, -10),
        ] {
            assert!(
                prewarm.contains(&SpeechSource {
                    text: text.into(),
                    model: model.into(),
                    speed_percent,
                    level_db,
                }),
                "missing prewarm for {text}"
            );
        }
        assert!(
            prewarm
                .iter()
                .all(|source| !source.text.starts_with("Retired "))
        );
    }

    #[test]
    fn empty_port_selector_clears_the_inherited_message_selector() {
        use crate::station_fixture::{PORT, SITE, configuration};

        let runtime = configuration(
            &[(PORT, "ridge")],
            &[
                (
                    SITE,
                    ResourceKind::Message,
                    "report",
                    json!({"content":"Ready", "dtmf_id":"8"}),
                ),
                (PORT, ResourceKind::Message, "report", json!({"dtmf_id":""})),
            ],
        );
        let site = &runtime.scopes[&ResourceScope::Site(SITE.parse().unwrap())].messages;
        let port = &runtime.scopes[&ResourceScope::Port(PORT.parse().unwrap())].messages;
        assert_eq!(site.definitions["report"].dtmf_id.as_deref(), Some("8"));
        assert!(port.definitions["report"].dtmf_id.is_none());
        assert_eq!(port.definitions["report"].content, "Ready");
        assert_eq!(port.effective["report"].1["dtmf_id"], "");
        assert!(port.warnings.is_empty());
    }

    #[test]
    fn port_media_storage_replaces_the_inherited_path_or_upload_and_keeps_morse() {
        use crate::station_fixture::{PORT, SITE, configuration};
        for (site_file, port_file, site_value, port_value) in [
            ("file", "file_contents", "/sounds/site.wav", WAVE),
            ("file_contents", "file", WAVE, "/sounds/port.wav"),
        ] {
            let mut original = json!({
                "name":"Clip",
                "morse":{"text":"CLIP","frequency_hz":730},
                "tone":{"sequence":"440/10"},
                "dtmf_id":"8"
            });
            original[site_file] = site_value.into();
            let mut replacement = json!({
                "name":"Clipped\0name",
                "dtmf_id":"8".repeat(64),
                "tone":{"sequence":""}
            });
            replacement[port_file] = port_value.into();
            let runtime = configuration(
                &[(PORT, "ridge")],
                &[
                    (SITE, ResourceKind::Message, "clip", original),
                    (PORT, ResourceKind::Message, "clip", replacement),
                ],
            );
            let scope = ResourceScope::Port(PORT.parse().unwrap());
            let messages = &runtime.scopes[&scope].messages;
            let (binding, fields) = &messages.effective["clip"];
            assert_eq!(fields[port_file], port_value);
            assert_eq!(fields["name"], "Clip");
            assert_eq!(fields["tone"]["sequence"], "");
            assert!(fields.get(site_file).is_none());
            for name in ["name", "dtmf_id"] {
                assert!(messages.warnings.iter().any(|warning| {
                    warning.resource == *binding
                        && warning.warning == ResourceWarning::InvalidValue(name)
                }));
            }
            assert_eq!(messages.source("clip", &[port_file]), Some(*binding));
            assert!(messages.source("clip", &[site_file]).is_none());
            let clip = &messages.definitions["clip"];
            assert_eq!(clip.dtmf_id.as_deref(), Some("8"));
            assert!(clip.media.tone.is_none());
            assert_eq!(clip.media.morse.as_ref().unwrap().text, "CLIP");
            assert_eq!(clip.morse_defaults.frequency_hz, 730);
            if port_file == "file" {
                assert_eq!(
                    clip.media.file.as_deref(),
                    Some(std::path::Path::new(port_value))
                );
                assert_eq!(messages.uploaded_sounds().count(), 0);
            } else {
                assert!(clip.media.file.is_none());
                assert_eq!(
                    messages.uploaded_sounds().cloned().collect::<Vec<_>>(),
                    vec![UploadedSound::from_base64(WAVE).unwrap()]
                );
            }
        }
    }

    #[test]
    fn scoped_named_message_rejects_ambiguous_payloads_and_duplicate_selectors() {
        use crate::capture::Fixture;
        use crate::station_fixture::{PORT, SECOND, SITE};

        let speech = ResolvedSpeechSettings {
            voice: String::new(),
            speed_percent: 100,
            level_db: -10,
        };
        let morse = ResolvedMorseSettings {
            frequency_hz: 800,
            speed_wpm: 20,
            level_db: -20,
        };
        let catalog = || {
            MessageCatalog::from_sources(
                "en-US",
                include_str!("../../../../../../messages/en-US.ftl"),
                None,
            )
            .unwrap()
        };
        let language = "en-US".parse().unwrap();
        let scope = ResourceScope::Port(PORT.parse().unwrap());
        for (key, invalid) in [
            (
                "invalid",
                json!({"content":"An override.","tone":{"sequence":"440/10"}}),
            ),
            ("invalid", json!({"content":"{ unclosed"})),
            (
                "invalid",
                json!({"file":"/sounds/clip.wav","file_contents":WAVE}),
            ),
            ("invalid", json!({"file_contents":"not base64"})),
            (
                "invalid",
                json!({"content":"One more selector.","dtmf_id":"9"}),
            ),
            ("invalid.name", json!({"content":"An invalid member ID."})),
        ] {
            let fixture = Fixture::new(
                &[(PORT, "ridge")],
                &[
                    (
                        SITE,
                        ResourceKind::Message,
                        "existing",
                        json!({"content":"Existing clip.","dtmf_id":"9"}),
                    ),
                    (PORT, ResourceKind::Message, key, invalid),
                ],
            );
            let candidate = fixture.candidate();
            let offending = fixture
                .registry
                .members()
                .iter()
                .find(|(_, name)| name.as_str() == key)
                .unwrap()
                .0;
            assert_eq!(
                candidate
                    .message_profiles(scope, catalog(), &language, &speech, &morse)
                    .err(),
                Some(PublicMessageError::Definition(offending))
            );
        }

        let fixture = Fixture::new(
            &[],
            &[(
                SITE,
                ResourceKind::Message,
                "standalone",
                json!({"content":"Site clip."}),
            )],
        );
        let candidate = fixture.candidate();
        let site = ResourceScope::Site(SITE.parse().unwrap());
        assert!(
            candidate
                .message_profiles(site, catalog(), &language, &speech, &morse)
                .unwrap()
                .recipes
                .contains_key("standalone")
        );
        for missing in [scope, ResourceScope::Site(SECOND.parse().unwrap())] {
            assert_eq!(
                candidate
                    .message_profiles(missing, catalog(), &language, &speech, &morse)
                    .err(),
                Some(PublicMessageError::MissingScope)
            );
        }
    }

    #[test]
    fn inherited_optional_translation_is_reported_at_its_owner_and_uses_the_installed_helper() {
        use crate::capture::Fixture;
        use crate::messages::{MessageArgument, MessageForms};
        use crate::station_fixture::{PORT, SITE};

        let fixture = Fixture::new(
            &[(PORT, "ridge")],
            &[(
                SITE,
                ResourceKind::Message,
                "report",
                json!({
                    "locales":{
                        "en-US":{"text":"{ report-location.text }","tts":"Report.","morse":"REPORT"},
                        "fr":{"text":"{ missing-form.text }"}
                    }
                }),
            )],
        );
        let base = include_str!("../../../../../../messages/en-US.ftl");
        let english =
            format!("{base}\nreport-location =\n    .text = Report from {{ $node-name }}\n");
        let candidate = fixture.candidate();
        let prepare = |scope| {
            candidate
                .message_profiles(
                    scope,
                    MessageCatalog::from_sources("fr", &english, None).unwrap(),
                    &"fr".parse().unwrap(),
                    &ResolvedSpeechSettings {
                        voice: "station.onnx".into(),
                        speed_percent: 100,
                        level_db: -10,
                    },
                    &ResolvedMorseSettings {
                        frequency_hz: 800,
                        speed_wpm: 20,
                        level_db: -20,
                    },
                )
                .unwrap()
        };
        let site = prepare(ResourceScope::Site(SITE.parse().unwrap()));
        let port = prepare(ResourceScope::Port(PORT.parse().unwrap()));
        let owner = site.effective["report"].0;
        assert_eq!(site.local[&owner.id]["locales"]["fr"], json!({}));
        assert_eq!(
            port.local[&owner.id]["locales"]["fr"]["text"],
            "{ missing-form.text }"
        );
        assert_eq!(port.effective["report"].1["locales"]["fr"], json!({}));
        for scope in [&site, &port] {
            assert!(scope.warnings.iter().any(|warning| {
                warning.resource == owner
                    && warning.warning == ResourceWarning::InvalidValue("locales")
            }));
            assert!(!scope.definitions.contains_key("report-location"));
            let args = BTreeMap::from([(
                "node-name".into(),
                MessageArgument::Forms(MessageForms {
                    text: "Ridge".into(),
                    tts: "Ridge".into(),
                    morse: "RIDGE".into(),
                }),
            )]);
            let forms = scope.catalog.format_named("report", &args).unwrap();
            assert_eq!(forms.text, "Report from Ridge");
            assert_eq!(forms.tts, "Report.");
            assert_eq!(forms.morse, "REPORT");
        }
    }

    #[test]
    fn recursive_message_merge_replaces_values_with_a_different_shape() {
        let mut inherited =
            json!({"name":"original","playback":{"repeat":true},"speech":{"model":"voice"}});
        let overlay = json!({"name":{"text":"new"},"playback":false,"speech":{"level_db":-10}});
        merge(
            inherited.as_object_mut().unwrap(),
            overlay.as_object().unwrap(),
        );
        assert_eq!(
            inherited,
            json!({"name":{"text":"new"},"playback":false,"speech":{"model":"voice","level_db":-10}})
        );
    }
}

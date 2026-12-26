//! Link station-authorized declarations into an immutable provider catalog.
use super::{
    Arguments, CatalogError, Handle, InheritedArguments, MessageCatalog, MessageForms, api, check,
    patterns::NativePattern,
    provider::{self, ffi::*},
    view,
};
use crate::config::BindingSource;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    ptr,
    sync::Arc,
};
use unic_langid::LanguageIdentifier;

/// JSON-localized public entry after field-specific configuration inheritance.
#[derive(Clone, Debug, Default)]
pub struct LocalizedMessage {
    /// Canonical language IDs and their individually parsed attributes.
    pub locales: BTreeMap<LanguageIdentifier, BTreeMap<String, NativePattern>>,
    /// Checked flat aliases declared by this message.
    pub bindings: BTreeMap<String, BindingSource>,
}

/// Required sources collected through every native reference of a message.
pub type MessageBindings = BTreeMap<String, BTreeMap<String, BindingSource>>;

pub(crate) struct RejectedAttribute {
    pub(crate) name: String,
    pub(crate) language: LanguageIdentifier,
    pub(crate) form: String,
    pub(crate) inherited: bool,
}

/// A separately compiled text-only fragment and its checked per-attempt argument sources.
#[derive(Clone)]
pub struct CompiledText {
    pub(super) handle: Arc<Handle>,
    pub(crate) static_morse: bool,
    pub(crate) fallback_bindings: BTreeMap<String, BindingSource>,
    pub(crate) inherited_bindings: BTreeMap<String, BindingSource>,
    /// Sources reached by this fragment's native references.
    pub bindings: BTreeMap<String, BindingSource>,
}

impl std::fmt::Debug for CompiledText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CompiledText")
    }
}
impl PartialEq for CompiledText {
    fn eq(&self, other: &Self) -> bool {
        let table = api().expect("live fragment").projection;
        // SAFETY: both fragments are live, including when their catalog was retired.
        unsafe { table.fragment_eq.unwrap()(self.handle.ptr(), other.handle.ptr()) != 0 }
    }
}
impl Eq for CompiledText {}

// These allocations back the borrowed C views for one call. Growing an outer
// vector only moves the string or vector headers, never their pointed-to bytes.
#[derive(Default)]
struct Input {
    strings: Vec<String>,
    bindings: Vec<Vec<rptadv_projection_binding>>,
    forms: Vec<Vec<rptadv_projection_form>>,
    messages: Vec<Vec<rptadv_projection_message>>,
}
impl Input {
    fn text(&mut self, value: String) -> rptadv_catalog_text {
        let span = view(&value);
        self.strings.push(value);
        span
    }
    fn aliases(
        &mut self,
        sources: &BTreeMap<String, BindingSource>,
    ) -> Result<rptadv_projection_bindings, CatalogError> {
        let mut bindings = Vec::with_capacity(sources.len());
        for (name, source) in sources {
            let (kind, identity) = match source {
                BindingSource::Sensor(key) => {
                    (RPTADV_PROJECTION_NUMBER, self.text(format!("sensor:{key}")))
                }
                BindingSource::Input(key) => {
                    (RPTADV_PROJECTION_NUMBER, self.text(format!("input:{key}")))
                }
                _ => (
                    RPTADV_PROJECTION_STANDARD,
                    view(source.standard_name().ok_or(CatalogError::InvalidMessage)?),
                ),
            };
            bindings.push(rptadv_projection_binding {
                name: view(name),
                kind,
                identity,
            });
        }
        let span = rptadv_projection_bindings {
            data: bindings.as_ptr(),
            count: bindings.len(),
        };
        self.bindings.push(bindings);
        Ok(span)
    }
    fn declarations(
        &mut self,
        input: &BTreeMap<String, LocalizedMessage>,
    ) -> Result<rptadv_projection_messages, CatalogError> {
        let mut messages = Vec::with_capacity(input.len());
        for (id, message) in input {
            let mut forms = Vec::new();
            for (language, localized) in &message.locales {
                let locale = self.text(language.to_string());
                forms.extend(
                    localized
                        .iter()
                        .map(|(attribute, pattern)| rptadv_projection_form {
                            locale,
                            attribute: view(attribute),
                            pattern: pattern.0.ptr(),
                        }),
                );
            }
            messages.push(rptadv_projection_message {
                id: view(id),
                forms: forms.as_ptr(),
                count: forms.len(),
                aliases: self.aliases(&message.bindings)?,
            });
            self.forms.push(forms);
        }
        let span = rptadv_projection_messages {
            data: messages.as_ptr(),
            count: messages.len(),
        };
        self.messages.push(messages);
        Ok(span)
    }
}

#[derive(Default)]
struct Metadata {
    names: Vec<String>,
    current: MessageBindings,
    fallback: MessageBindings,
    inherited: MessageBindings,
    rejected: Vec<RejectedAttribute>,
    invalid: bool,
}

impl Metadata {
    fn scope(&mut self, scope: u32) -> &mut MessageBindings {
        match scope {
            RPTADV_PROJECTION_CURRENT => &mut self.current,
            RPTADV_PROJECTION_FALLBACK => &mut self.fallback,
            RPTADV_PROJECTION_INHERITED => &mut self.inherited,
            _ => {
                self.invalid = true;
                &mut self.current
            }
        }
    }

    fn inspect(catalog: &Handle, fragment: *const c_void) -> Result<Self, CatalogError> {
        let mut metadata = Self::default();
        let visitor = rptadv_projection_visitor {
            context: ptr::from_mut(&mut metadata).cast(),
            named: Some(named),
            binding: Some(binding),
            rejected: Some(rejected),
            empty: Some(empty),
        };
        // SAFETY: handles are live. The visitor exclusively borrows metadata
        // during synchronous calls and copies every borrowed string.
        check(unsafe { api()?.projection.inspect.unwrap()(catalog.ptr(), fragment, &visitor) })?;
        metadata.finish()
    }

    fn finish(self) -> Result<Self, CatalogError> {
        if self.invalid {
            return Err(CatalogError::InvalidMessage);
        }
        Ok(self)
    }
}

// SAFETY: the inspect visitor owns the context for each callback, and the
// provider lends valid UTF-8 spans until return. Never unwind on bad metadata.
unsafe extern "C" fn named(context: *mut c_void, id: rptadv_catalog_text) {
    unsafe {
        (*context.cast::<Metadata>()).names.push(provider::copy(id));
    }
}
unsafe extern "C" fn empty(context: *mut c_void, id: rptadv_catalog_text, scope: u32) {
    unsafe {
        (*context.cast::<Metadata>())
            .scope(scope)
            .entry(provider::copy(id))
            .or_default();
    }
}
unsafe extern "C" fn binding(
    context: *mut c_void,
    id: rptadv_catalog_text,
    scope: u32,
    binding: rptadv_projection_binding,
) {
    let metadata = unsafe { &mut *context.cast::<Metadata>() };
    let identity = unsafe { provider::copy(binding.identity) };
    let source = match binding.kind {
        RPTADV_PROJECTION_STANDARD => BindingSource::standard_argument(&identity),
        RPTADV_PROJECTION_NUMBER => BindingSource::from_public_path(&identity)
            .filter(|s| matches!(s, BindingSource::Sensor(_) | BindingSource::Input(_))),
        _ => None,
    };
    if let Some(source) = source {
        let (id, name) = unsafe { (provider::copy(id), provider::copy(binding.name)) };
        metadata
            .scope(scope)
            .entry(id)
            .or_default()
            .insert(name, source);
    } else {
        metadata.invalid = true;
    }
}
unsafe extern "C" fn rejected(
    context: *mut c_void,
    id: rptadv_catalog_text,
    locale: rptadv_catalog_text,
    attribute: rptadv_catalog_text,
    inherited: u32,
) {
    let metadata = unsafe { &mut *context.cast::<Metadata>() };
    if let Ok(language) = unsafe { provider::copy(locale) }.parse() {
        metadata.rejected.push(RejectedAttribute {
            name: unsafe { provider::copy(id) },
            language,
            form: unsafe { provider::copy(attribute) },
            inherited: inherited != 0,
        });
    } else {
        metadata.invalid = true;
    }
}

impl MessageCatalog {
    /// Add effective JSON forms above installed assets, preparing each reference inside its
    /// actual locale bundle. Return the one argument map needed by each named format call.
    pub fn project_locales(
        self,
        locale: &LanguageIdentifier,
        messages: &BTreeMap<String, LocalizedMessage>,
    ) -> Result<(Self, MessageBindings), CatalogError> {
        self.project_message_sources(locale, messages, &BTreeSet::new(), &BTreeMap::new())
            .map(|(catalog, bindings, _)| (catalog, bindings))
    }

    /// Remove replaced media/composition IDs from the native text namespace before link checks.
    pub(crate) fn project_message_sources(
        mut self,
        locale: &LanguageIdentifier,
        messages: &BTreeMap<String, LocalizedMessage>,
        media: &BTreeSet<String>,
        previous: &BTreeMap<String, LocalizedMessage>,
    ) -> Result<(Self, MessageBindings, Vec<RejectedAttribute>), CatalogError> {
        let mut data = Input::default();
        let ids = media.iter().map(|s| view(s)).collect::<Vec<_>>();
        let input = rptadv_projection_input {
            current: data.declarations(messages)?,
            inherited: data.declarations(previous)?,
            media: ids.as_ptr(),
            media_count: ids.len(),
            locale: data.text(locale.to_string()),
        };
        let table = api()?.projection;
        // SAFETY: self is an exclusive candidate. Project consumes the handle
        // and replaces its slot on both success and failure. No views escape.
        self.handle
            .replace(|slot| unsafe { table.project.unwrap()(slot, &input) })?;
        self.inspect()?;
        let result = Metadata::inspect(&self.handle, ptr::null())?;
        self.names = result.names;
        self.fallback_bindings = result.fallback;
        self.inherited_bindings = result.inherited;
        Ok((self, result.current, result.rejected))
    }

    pub(crate) fn named_ids(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(String::as_str)
    }

    /// Compile an ordinary textual part against the projected English and selected-locale
    /// bundles. A missing optional native reference can use the whole English form.
    pub fn compile_text(
        &self,
        pattern: NativePattern,
        declared: &BTreeMap<String, BindingSource>,
        _messages: &BTreeMap<String, LocalizedMessage>,
    ) -> Result<CompiledText, CatalogError> {
        // The linked generation retains its declarations. Only inline aliases
        // need to cross the boundary during fragment compilation.
        let table = api()?.projection;
        let mut data = Input::default();
        let aliases = data.aliases(declared)?;
        let mut morse = 0;
        // SAFETY: both handles and all input spans remain live through compile.
        let handle = Handle::acquire(table.release_fragment.unwrap(), |out| unsafe {
            table.compile.unwrap()(self.handle.ptr(), pattern.0.ptr(), aliases, &mut morse, out)
        })?;
        let mut metadata = Metadata::inspect(&self.handle, handle.ptr())?;
        Ok(CompiledText {
            handle: Arc::new(handle),
            static_morse: morse != 0,
            bindings: metadata.current.remove("").unwrap_or_default(),
            fallback_bindings: metadata.fallback.remove("").unwrap_or_default(),
            inherited_bindings: metadata.inherited.remove("").unwrap_or_default(),
        })
    }

    pub(crate) fn validate_named(
        &self,
        id: &str,
        current: &Arguments,
    ) -> Result<MessageForms, CatalogError> {
        self.resolve(id, None, current, None, false, true)
    }

    pub(crate) fn format_named_scoped(
        &self,
        id: &str,
        current: &Arguments,
        inherited: &InheritedArguments,
    ) -> Result<MessageForms, CatalogError> {
        self.resolve(id, None, current, Some(inherited), false, false)
    }

    /// Format a native part in the existing catalog. Its bytes never enter a parser.
    pub fn format_text(
        &self,
        fragment: &CompiledText,
        args: &BTreeMap<String, super::MessageArgument>,
    ) -> Result<super::MessageForms, CatalogError> {
        self.format_text_for(fragment, args, false)
    }

    pub(crate) fn format_text_for(
        &self,
        fragment: &CompiledText,
        args: &BTreeMap<String, super::MessageArgument>,
        spoken: bool,
    ) -> Result<super::MessageForms, CatalogError> {
        self.format_text_scoped(fragment, args, None, spoken, false)
    }

    pub(crate) fn validate_fragment(
        &self,
        fragment: &CompiledText,
        args: &BTreeMap<String, super::MessageArgument>,
        spoken: bool,
    ) -> Result<super::MessageForms, CatalogError> {
        self.format_text_scoped(fragment, args, None, spoken, true)
    }

    pub(crate) fn format_text_scoped(
        &self,
        fragment: &CompiledText,
        current: &Arguments,
        inherited: Option<&InheritedArguments>,
        spoken: bool,
        validate: bool,
    ) -> Result<MessageForms, CatalogError> {
        self.resolve("", Some(fragment), current, inherited, spoken, validate)
    }

    fn resolve(
        &self,
        id: &str,
        fragment: Option<&CompiledText>,
        current: &Arguments,
        inherited: Option<&InheritedArguments>,
        spoken: bool,
        validate: bool,
    ) -> Result<MessageForms, CatalogError> {
        let table = api()?.projection;
        let values = provider::arguments(current);
        let prior = inherited.map(|args| provider::arguments(&args.available));
        let scope = |input: &[rptadv_catalog_argument]| rptadv_projection_arguments {
            data: input.as_ptr(),
            count: input.len(),
        };
        let missing = inherited
            .into_iter()
            .flat_map(|args| &args.unavailable)
            .map(|(name, label)| rptadv_projection_unavailable {
                name: view(name),
                label: view(label),
            })
            .collect::<Vec<_>>();
        let request = rptadv_projection_request {
            id: view(id),
            fragment: fragment.map_or(ptr::null(), |text| text.handle.ptr()),
            spoken: spoken.into(),
            validate: validate.into(),
            current: scope(&values),
            inherited: scope(prior.as_deref().unwrap_or(&values)),
            missing: missing.as_ptr(),
            missing_count: missing.len(),
        };
        // SAFETY: typed arguments, referenced values, and both handles are
        // live for the synchronous rendering and its one borrowed callback.
        provider::render(|sink, context| unsafe {
            table.render.unwrap()(self.handle.ptr(), &request, sink, context)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{MessageArgument, MessageForms};

    #[test]
    fn unknown_scopes_identities_and_locales_do_not_create_station_bindings() {
        let mut metadata = Metadata::default();
        let context = ptr::from_mut(&mut metadata).cast();
        // SAFETY: exercise the actual synchronous visitor with borrowed spans.
        unsafe { empty(context, view("notice"), 99) };
        assert!(metadata.finish().is_err());
        for (kind, identity) in [
            (RPTADV_PROJECTION_STANDARD, "unapproved"),
            (RPTADV_PROJECTION_NUMBER, "node.callsign"),
            (99, "sensor:level"),
        ] {
            let mut metadata = Metadata::default();
            let value = rptadv_projection_binding {
                name: view("reading"),
                kind,
                identity: view(identity),
            };
            unsafe {
                binding(
                    ptr::from_mut(&mut metadata).cast(),
                    view("notice"),
                    RPTADV_PROJECTION_CURRENT,
                    value,
                )
            };
            assert!(metadata.finish().is_err());
        }
        let mut metadata = Metadata::default();
        unsafe {
            rejected(
                ptr::from_mut(&mut metadata).cast(),
                view("notice"),
                view("?"),
                view("text"),
                0,
            )
        };
        assert!(metadata.finish().is_err());
    }

    #[test]
    fn input_and_sensor_with_the_same_key_are_distinct_after_projection() {
        let (catalog, _) = projected(&BTreeMap::new(), "en-US").unwrap();
        let declared = BTreeMap::from([
            ("door".into(), BindingSource::Input("status".into())),
            ("temp".into(), BindingSource::Sensor("status".into())),
            ("clock".into(), BindingSource::Time),
        ]);
        let fragment = catalog
            .compile_text(
                NativePattern::parse("{ $clock } / { $door } / { $temp }").unwrap(),
                &declared,
                &BTreeMap::new(),
            )
            .unwrap();
        assert_eq!(fragment.bindings, declared);
    }

    fn localized(rows: &[(&str, &str, &str)]) -> LocalizedMessage {
        let mut def = LocalizedMessage::default();
        for (lang, form, pattern) in rows {
            def.locales
                .entry(lang.parse().unwrap())
                .or_default()
                .insert((*form).into(), NativePattern::parse(pattern).unwrap());
        }
        def
    }

    fn projected(
        defs: &BTreeMap<String, LocalizedMessage>,
        lang: &str,
    ) -> Result<(MessageCatalog, MessageBindings), CatalogError> {
        MessageCatalog::from_sources("en-US", super::super::ENGLISH, None)?
            .project_locales(&lang.parse().unwrap(), defs)
    }

    #[test]
    fn french_unit_suffix_keeps_silent_morse_and_uses_english_speech() {
        let french = r#"
-implicit-unit = { "" }
-frequency-suffix = { -implicit-unit }
remote-unit =
    .morse = { $units ->
        [1] { -frequency-suffix }
        [2] MW
       *[other] { "" }
    }
"#;
        let text = "{ $units ->\n [1] Hz\n [2] mW\n *[other] { \"\" }\n}";
        let definitions =
            BTreeMap::from([("remote-unit".into(), localized(&[("fr", "text", text)]))]);
        let installed =
            MessageCatalog::from_sources("fr", super::super::ENGLISH, Some(french)).unwrap();
        let (catalog, _) = installed
            .project_locales(&"fr".parse().unwrap(), &definitions)
            .unwrap();

        for (units, text, speech, morse) in
            [(1.0, "Hz", "hertz", ""), (2.0, "mW", "milliwatts", "MW")]
        {
            let args = BTreeMap::from([("units".into(), MessageArgument::Number(units))]);
            let forms = catalog.format_named("remote-unit", &args).unwrap();
            assert_eq!(forms.text, text);
            assert_eq!(forms.tts, speech);
            assert_eq!(forms.morse, morse);
        }
    }

    #[test]
    fn review35_morse_fallback_checks_english_and_optional_independently() {
        for (english, french, safe) in [("OK", "你好", true), ("你好", "OK", false)] {
            let defs = BTreeMap::from([(
                "custom".into(),
                localized(&[
                    ("en-US", "text", "Text"),
                    ("en-US", "tts", "Spoken"),
                    ("en-US", "morse", english),
                    ("fr", "morse", french),
                ]),
            )]);
            let result = projected(&defs, "fr");
            if safe {
                assert_eq!(
                    result
                        .unwrap()
                        .0
                        .format_named("custom", &Default::default())
                        .unwrap()
                        .morse,
                    "OK"
                );
            } else {
                assert!(result.is_err());
            }
        }
    }
    #[test]
    fn installed_helper_forms_and_inherited_locales_agree_on_the_captured_sensor() {
        let en = "en-US".parse().unwrap();
        let fr = "fr".parse().unwrap();
        for second in ["north", "south"] {
            let sensor = |name: &str| BindingSource::Sensor(name.into());
            let reading = |name: &str| {
                let mut entry = localized(&[
                    ("en-US", "text", "{ $reading }"),
                    ("en-US", "tts", "{ $reading }"),
                    ("en-US", "morse", "{ $reading }"),
                    ("fr", "text", "{ $reading }"),
                    ("fr", "tts", "{ $reading }"),
                    ("fr", "morse", "{ $reading }"),
                ]);
                entry.bindings.insert("reading".into(), sensor(name));
                entry
            };
            let forms = BTreeMap::from([
                ("north-reading".into(), reading("north")),
                ("south-reading".into(), reading(second)),
            ]);
            let english = format!(
                "{}\nreading-summary =\n    .text = {{ north-reading.text }}\n    .tts = {{ south-reading.tts }}\n",
                super::super::ENGLISH
            );
            let result = MessageCatalog::from_sources("en-US", &english, None)
                .unwrap()
                .project_locales(&en, &forms);
            if second == "north" {
                let (_, bindings) = result.unwrap();
                assert_eq!(bindings["reading-summary"]["reading"], sensor("north"));
            } else {
                assert!(matches!(result, Err(CatalogError::InvalidMessage)));
            }

            let english = format!(
                "{}\nselected-reading = {{ north-reading.text }}\n",
                super::super::ENGLISH
            );
            let french = "selected-reading = { south-reading.text }";
            let (catalog, _, _) = MessageCatalog::from_sources("fr", &english, Some(french))
                .unwrap()
                .project_message_sources(&fr, &forms, &BTreeSet::new(), &forms)
                .unwrap();
            let fragment = catalog.compile_text(
                NativePattern::parse("ROOM { selected-reading }").unwrap(),
                &BTreeMap::new(),
                &forms,
            );
            if second == "north" {
                let text = fragment.unwrap();
                assert_eq!(text.bindings["reading"], sensor("north"));
                assert_eq!(text.inherited_bindings["reading"], sensor("north"));
            } else {
                assert!(matches!(fragment, Err(CatalogError::InvalidMessage)));
            }
        }
    }

    #[test]
    fn inline_reading_uses_the_inherited_binding_when_the_port_value_is_absent() {
        let reading = |source| {
            let mut entry = localized(&[
                ("en-US", "text", "{ $reading }"),
                ("en-US", "tts", "{ $reading }"),
                ("en-US", "morse", "{ $reading }"),
            ]);
            entry.bindings.insert("reading".into(), source);
            BTreeMap::from([("reading-part".into(), entry)])
        };
        let current = reading(BindingSource::Sensor("port-room".into()));
        let previous = reading(BindingSource::Sensor("site-room".into()));
        let (catalog, _, _) = MessageCatalog::from_sources("en-US", super::super::ENGLISH, None)
            .unwrap()
            .project_message_sources(
                &"en-US".parse().unwrap(),
                &current,
                &BTreeSet::new(),
                &previous,
            )
            .unwrap();
        let fragment = catalog
            .compile_text(
                NativePattern::parse("ROOM { reading-part.text }").unwrap(),
                &BTreeMap::new(),
                &current,
            )
            .unwrap();
        assert_eq!(
            fragment.bindings["reading"],
            BindingSource::Sensor("port-room".into())
        );
        assert_eq!(
            fragment.inherited_bindings["reading"],
            BindingSource::Sensor("site-room".into())
        );
        let inherited = super::super::InheritedArguments {
            available: BTreeMap::from([("reading".into(), MessageArgument::Number(7.0))]),
            unavailable: BTreeMap::new(),
        };
        let rendered = catalog
            .format_text_scoped(&fragment, &BTreeMap::new(), Some(&inherited), true, false)
            .unwrap();
        assert_eq!(rendered.text, "ROOM 7");
        assert_eq!(rendered.morse, "ROOM 7");
        assert!(matches!(
            catalog.compile_text(
                NativePattern::parse("{ absent.text }").unwrap(),
                &BTreeMap::new(),
                &current,
            ),
            Err(CatalogError::InvalidMessage)
        ));
    }
    #[test]
    fn review35_installed_native_standard_bindings_are_addressable() {
        let (_, bindings) = projected(&BTreeMap::new(), "en-US").unwrap();
        assert_eq!(
            bindings.get("site-time").and_then(|b| b.get("time")),
            Some(&BindingSource::Time)
        );
    }

    #[test]
    fn a_recording_replaces_installed_text_under_the_same_id() {
        let source = format!(
            "{}\n### Local workshop label\n-name = Workshop\nnotice =\n    .text = {{ -name }}\n    .tts = Workshop\n    .morse = WORKSHOP",
            super::super::ENGLISH
        );
        let installed = || MessageCatalog::from_sources("en-US", &source, None).unwrap();
        let locale = "en-US".parse().unwrap();
        let (text, _) = installed()
            .project_locales(&locale, &BTreeMap::new())
            .unwrap();
        assert!(text.named_ids().any(|id| id == "notice"));
        assert!(!text.named_ids().any(|id| id == "name"));

        let (catalog, _, _) = installed()
            .project_message_sources(
                &locale,
                &BTreeMap::new(),
                &BTreeSet::from(["notice".into()]),
                &BTreeMap::new(),
            )
            .unwrap();
        assert!(!catalog.named_ids().any(|id| id == "notice"));
        assert!(catalog.named_ids().any(|id| id == "no-links"));
        assert!(catalog.format_named("notice", &BTreeMap::new()).is_err());
    }

    #[test]
    fn inline_fragment_uses_english_until_its_reference_is_translated() {
        let message = localized(&[
            ("en-US", "text", "Workshop"),
            ("en-US", "tts", "Workshop"),
            ("en-US", "morse", "WORKSHOP"),
        ]);
        let mut defs = BTreeMap::from([("notice".into(), message)]);
        let lookup = |defs: &BTreeMap<String, LocalizedMessage>, source: &str| {
            let (catalog, _) = projected(defs, "fr").unwrap();
            let fragment = catalog
                .compile_text(
                    NativePattern::parse(source).unwrap(),
                    &BTreeMap::new(),
                    defs,
                )
                .unwrap();
            let forms = catalog.format_text(&fragment, &BTreeMap::new()).unwrap();
            (fragment, forms)
        };
        let source = "{ notice.text }";
        let (original, forms) = lookup(&defs, source);
        assert_eq!(forms.text, "Workshop");
        assert_eq!(original, lookup(&defs, source).0);
        assert_ne!(original, lookup(&defs, "Today: { notice.text }").0);
        assert_eq!(format!("{original:?}"), "CompiledText");

        defs.get_mut("notice").unwrap().locales.insert(
            "fr".parse().unwrap(),
            BTreeMap::from([("text".into(), NativePattern::parse("Atelier").unwrap())]),
        );
        let (translated, forms) = lookup(&defs, source);
        assert_eq!(forms.text, "Atelier");
        assert_ne!(original, translated);
    }

    #[test]
    fn round_two_correlated_selects_preserve_feasible_variants() {
        for (form, x, y) in [
            ("text", "X".repeat(70), "Y".to_owned()),
            ("morse", "E".into(), "你好".into()),
        ] {
            let pattern = format!(
                "{{ $node-name ->\n [station] {x}\n *[other] {y}\n}}{{ $node-name ->\n [station] {y}\n *[other] {x}\n}}"
            );
            let custom = localized(&[
                ("en-US", "text", "OK"),
                ("en-US", "tts", "OK"),
                ("en-US", "morse", "OK"),
                ("en-US", form, &pattern),
            ]);
            let (catalog, _) =
                projected(&BTreeMap::from([("notice".into(), custom)]), "en-US").unwrap();
            for name in ["station", "other"] {
                let args = BTreeMap::from([(
                    "node-name".into(),
                    MessageArgument::Forms(MessageForms {
                        text: name.into(),
                        tts: name.into(),
                        morse: name.into(),
                    }),
                )]);
                let result = catalog.format_named("notice", &args).unwrap();
                assert_eq!(result.attribute(form).len(), x.len() + y.len());
            }
        }
    }

    #[test]
    fn review35_static_nondefault_selector_arm_is_checked() {
        for (attr, bad) in [("text", "X".repeat(128)), ("morse", "你好".to_owned())] {
            let pattern = format!("{{ $node-name ->\n [station] {bad}\n *[other] OK\n}}");
            let mut entry = localized(&[
                ("en-US", "text", "OK"),
                ("en-US", "tts", "OK"),
                ("en-US", "morse", "OK"),
            ]);
            entry
                .locales
                .get_mut(&"en-US".parse().unwrap())
                .unwrap()
                .insert(attr.into(), NativePattern::parse(&pattern).unwrap());
            assert!(projected(&BTreeMap::from([("custom".into(), entry)]), "en-US").is_err());
        }
    }
    #[test]
    fn json_locale_native_links_resolve_in_the_effective_bundle_per_form() {
        let sub = localized(&[
            ("en-US", "text", "{ $peer-callsign }"),
            ("en-US", "tts", "{ $peer-callsign }"),
            ("en-US", "morse", "{ $peer-callsign }"),
            ("fr", "text", "FR { $peer-callsign }"),
        ]);
        let root = localized(&[
            ("en-US", "text", "EN { identity.text }"),
            ("en-US", "tts", "Say { identity.tts }"),
            ("en-US", "morse", "{ identity.morse }"),
            ("fr", "text", "{ identity.text }"),
            ("fr", "tts", "{ absent.tts }"),
        ]);
        let defs = BTreeMap::from([("identity".into(), sub), ("report".into(), root)]);
        let locale = "fr".parse().unwrap();
        let (catalog, bindings) =
            MessageCatalog::from_sources("en-US", super::super::ENGLISH, None)
                .unwrap()
                .project_locales(&locale, &defs)
                .unwrap();
        assert_eq!(
            bindings["report"]["peer-callsign"],
            BindingSource::standard_argument("peer-callsign").unwrap()
        );
        let values = BTreeMap::from([(
            "peer-callsign".into(),
            MessageArgument::Forms(MessageForms {
                text: "{ tone }".into(),
                tts: "one".into(),
                morse: "ONE".into(),
            }),
        )]);
        let forms = catalog.format_named("report", &values).unwrap();
        assert_eq!(forms.text, "FR { tone }");
        assert_eq!(forms.tts, "Say one");
        assert_eq!(forms.morse, "ONE");
        assert!(!catalog.translation_warnings().is_empty());
    }

    #[test]
    fn rejects_invalid_authored_message_members_before_projection() {
        let forms = localized(&[
            ("en-US", "text", "Ready"),
            ("en-US", "tts", "Ready"),
            ("en-US", "morse", "READY"),
        ]);
        for name in ["2-meter-notice".to_owned(), "a".repeat(64)] {
            let definitions = BTreeMap::from([(name, forms.clone())]);
            assert!(matches!(
                projected(&definitions, "en-US"),
                Err(CatalogError::InvalidMessage)
            ));
        }
        let mut unsupported = forms.clone();
        unsupported
            .locales
            .values_mut()
            .next()
            .unwrap()
            .insert("caption".into(), NativePattern::parse("Ready").unwrap());
        assert!(matches!(
            projected(&BTreeMap::from([("notice".into(), unsupported)]), "en-US"),
            Err(CatalogError::InvalidMessage)
        ));

        let mut bad_alias = forms;
        bad_alias
            .bindings
            .insert("s-meter reading".into(), BindingSource::Time);
        assert!(matches!(
            projected(&BTreeMap::from([("notice".into(), bad_alias)]), "en-US"),
            Err(CatalogError::InvalidMessage)
        ));
    }

    #[test]
    fn json_english_rejects_cycles_conflicts_and_unreachable_branch_errors() {
        let def = localized(&[
            ("en-US", "text", "ok"),
            ("en-US", "tts", "ok"),
            ("en-US", "morse", "ok"),
        ]);
        for text in [
            "{ report.text }",
            "{ $node-name ->\n [hidden] { missing.morse }\n *[other] ok\n}",
            "{ $unknown }",
        ] {
            let mut root = def.clone();
            root.locales
                .get_mut(&"en-US".parse::<LanguageIdentifier>().unwrap())
                .unwrap()
                .insert("text".into(), NativePattern::parse(text).unwrap());
            let defs = BTreeMap::from([("report".into(), root)]);
            assert!(
                MessageCatalog::from_sources("en-US", super::super::ENGLISH, None)
                    .unwrap()
                    .project_locales(&"en-US".parse().unwrap(), &defs)
                    .is_err()
            );
        }
        let mut root = def;
        root.bindings
            .insert("node-name".into(), BindingSource::Time);
        assert!(
            MessageCatalog::from_sources("en-US", super::super::ENGLISH, None)
                .unwrap()
                .project_locales(
                    &"en-US".parse().unwrap(),
                    &BTreeMap::from([("report".into(), root)])
                )
                .is_err()
        );
    }
}

use super::*;
use crate::{
    composition::{Composition, MorseRequirement},
    config::resources::candidate::ResourceKind,
    messages::{MessageArgument, MessageForms},
    schedule::Weekday,
    site::{Observation, ReadingQuality},
};
use std::sync::Arc;

use crate::station_fixture::projected_telemetry;
use serde_json::{Value, json};

fn english_catalog() -> MessageCatalog {
    MessageCatalog::from_sources("en-US", crate::messages::ENGLISH, None).unwrap()
}

fn recipe(content: &str) -> Composition {
    registered_recipe(content, &[]).0
}

// Match the production owner. A compiled fragment is valid only for the
// scoped catalog that supplied its checked references and bindings.
fn registered_recipe(
    content: &str,
    members: &[(&str, Value)],
) -> (Composition, Arc<MessageCatalog>) {
    let rows = members
        .iter()
        .map(|(name, body)| (ResourceKind::Message, *name, body.clone()))
        .collect::<Vec<_>>();
    let (_, messages, _) = projected_telemetry(&rows).unwrap();
    let recipe = messages
        .compile_inline(content, MorseRequirement::Required)
        .unwrap();
    (recipe, Arc::clone(&messages.catalog))
}

#[test]
fn composition_catalog_contract_is_checked_before_admission() {
    for fields in [
        json!({"content":"{ unknown-message }"}),
        json!({"content":"你好"}),
        json!({"file":"id.wav"}),
    ] {
        assert!(projected_telemetry(&[(ResourceKind::Message, "bad", fields)]).is_err());
    }
    assert!(
        projected_telemetry(&[(
            ResourceKind::Message,
            "good",
            json!({"content":"Good","dtmf_id":"2"})
        )])
        .is_ok()
    );
}

#[test]
fn runtime_preparation_rejects_speech_expansion_beyond_the_telemetry_bound() {
    // The public callsign stays within 63 bytes, but spelling its characters
    // and the literal prefix would exceed the independently bounded speech form.
    let recipe = registered_recipe("ID { $node-callsign }", &[]);
    let mut values = snapshot();
    values.callsign = format!("{}A", "A1".repeat(31));
    assert_eq!(values.callsign.len(), 63);
    let speech = registered_recipe(
        "{ voice-report }",
        &[(
            "voice-report",
            json!({"speech":{"text":"ID { $node-callsign }"},"morse":{"text":"ID"}}),
        )],
    );
    for (composition, catalog) in [recipe, speech] {
        assert!(composition.prepare(&catalog, &snapshot()).is_ok());
        assert_eq!(
            composition.prepare(&catalog, &values).err(),
            Some(CompositionError::Preparation)
        );
    }
}

#[test]
fn composition_catalog_contract_requires_a_usable_complete_morse_form() {
    let recipe = recipe("ID");
    for invalid in [String::new(), "你好".into(), "E".repeat(128), "E\0".into()] {
        let forms = MessageForms {
            text: "Valid".into(),
            tts: "Valid".into(),
            morse: invalid,
        };
        assert!(spoken_source(forms, recipe.settings_for(None)).is_err());
    }
}

#[test]
fn rendered_message_bounds_apply_separately_to_display_and_spoken_forms() {
    let recipe = recipe("Bounded report.");
    for (text, tts) in [
        ("x".repeat(128), "Short".into()),
        ("Short".into(), "x".repeat(128)),
        ("Short".into(), "A\0B".into()),
    ] {
        assert_eq!(
            spoken_source(
                MessageForms {
                    text,
                    tts,
                    morse: "REPORT".into()
                },
                recipe.settings_for(None)
            )
            .err(),
            Some(CompositionError::TooLarge)
        );
    }
}

#[test]
fn composition_admission_rejects_duplicate_selectors() {
    let rows = [
        (
            ResourceKind::Message,
            "a",
            json!({"content":"First","dtmf_id":"1"}),
        ),
        (
            ResourceKind::Message,
            "b",
            json!({"content":"Second","dtmf_id":"1"}),
        ),
    ];
    assert!(projected_telemetry(&rows).is_err());
}

#[test]
fn composition_value_forms_and_invalid_observations() {
    let catalog = english_catalog();
    let mut values = snapshot();
    for (source, speech, morse) in [
        (BindingSource::Node, "node,5,2,4,9,5,0", "524950"),
        (BindingSource::Callsign, "K,G,0,B,P", "KG0BP"),
        (BindingSource::Date, "2026-10-18", "2026-10-18"),
        (
            BindingSource::Time,
            "\u{2067}one\u{2063}twenty-five\u{2063}PM\u{2069}",
            "1:25 PM",
        ),
        (
            BindingSource::TimeWithSeconds,
            "\u{2068}one\u{2063}twenty-five\u{2063}and\u{2063}oh\u{2063}nine\u{2063}seconds\u{2063}PM\u{2069}",
            "1:25:09 PM",
        ),
    ] {
        let BoundValue::Available(MessageArgument::Forms(forms)) =
            values.binding(&source, &catalog).unwrap()
        else {
            panic!("forms")
        };
        assert_eq!(forms.tts, speech);
        assert_eq!(forms.morse, morse);
    }
    for (quality, observed_at_ms, value) in [
        (
            ReadingQuality::Fault,
            Some(1),
            Some(MessageArgument::Number(75.0)),
        ),
        (
            ReadingQuality::Valid,
            None,
            Some(MessageArgument::Number(75.0)),
        ),
        (
            ReadingQuality::Valid,
            Some(1),
            Some(MessageArgument::Number(f64::NAN)),
        ),
        (ReadingQuality::Valid, Some(1), None),
    ] {
        values.sensors.insert(
            "meter".into(),
            Observation {
                quality,
                observed_at_ms,
                value,
            },
        );
        assert_eq!(
            values
                .binding(&BindingSource::Sensor("meter".into()), &catalog)
                .unwrap(),
            BoundValue::Unavailable("meter")
        );
    }
    values.callsign.clear();
    assert_eq!(
        TextValues::Playback(&values, true).binding(&BindingSource::Callsign, &catalog),
        Ok(BoundValue::Available(MessageArgument::Forms(forms(""))))
    );
}

#[test]
fn optional_compositions_never_emit_a_partial_morse_substitute() {
    use crate::composition::PublicMessageSource;
    use crate::messages::patterns::NativePattern;
    let (_, messages, _) = projected_telemetry(&[]).unwrap();
    let mut file = messages.renderer_defaults().clone();
    file.media.file = Some("message.wav".into());
    let sources = BTreeMap::from([(
        "recorded".into(),
        PublicMessageSource::Media {
            speech: None,
            morse: None,
        },
    )]);
    for content in ["Before. { recorded } After.", "{ recorded } Before."] {
        let p = Composition::compile_public(
            messages.renderer_defaults().clone(),
            &PublicMessageSource::Content(NativePattern::parse(content).unwrap()),
            Arc::new(BTreeMap::from([("recorded".into(), file.clone())])),
            &sources,
            &BTreeMap::new(),
            &messages.catalog,
            MorseRequirement::Optional,
        )
        .unwrap()
        .prepare(&messages.catalog, &snapshot())
        .unwrap();
        assert!(p.primary.len() >= 2);
        assert!(p.primary.iter().any(|s| s.file.is_some()));
        assert!(p.morse.is_empty());
    }
    let mut voice = messages.renderer_defaults().clone();
    voice.media.speech = Some(SpeechSource {
        text: "Spoken update.".into(),
        model: "local.onnx".into(),
        speed_percent: 100,
        level_db: 0,
    });
    let speech_only = Composition::compile_public(
        voice,
        &PublicMessageSource::Media {
            speech: Some(NativePattern::parse("Spoken update.").unwrap()),
            morse: None,
        },
        Arc::new(BTreeMap::new()),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &messages.catalog,
        MorseRequirement::Optional,
    )
    .unwrap()
    .prepare(&messages.catalog, &snapshot())
    .unwrap();
    assert_eq!(
        speech_only.primary[0].speech.as_ref().unwrap().text,
        "Spoken update."
    );
    assert!(speech_only.morse.is_empty());
    let (recipe, catalog) = registered_recipe(
        "Before. { attention } After.",
        &[("attention", json!({"tone":{"sequence":"500/10"}}))],
    );
    let p = recipe.prepare(&catalog, &snapshot()).unwrap();
    assert_eq!(p.primary.len(), 3);
    assert!(p.primary[1].tone.is_some());
    assert_eq!(
        p.morse.iter().map(|m| m.text.trim()).collect::<Vec<_>>(),
        ["Before.", "After."]
    );
}

fn snapshot() -> MessageValueSnapshot {
    MessageValueSnapshot {
        civil: CivilTime::new(2026, 10, 18, Weekday::Sunday, 13, 25).unwrap(),
        civil_second: 9,
        time_format: TimeFormat::TwelveHour,
        node: "524950".into(),
        callsign: "KG0BP".into(),
        port: Default::default(),
        event: None,
        builtin: Default::default(),
        links: MessageForms {
            text: "No links".into(),
            tts: "No links".into(),
            morse: "NO LINKS".into(),
        },
        sensors: BTreeMap::new(),
        inputs: BTreeMap::new(),
        time_remaining: None,
    }
}

#[test]
fn composition_values_are_data_and_stale_reading_replaces_only_its_segment() {
    let (recipe, catalog) = registered_recipe(
        "Before. { site-temperature } After.",
        &[(
            "site-temperature",
            json!({"bindings":{"temperature":"sensor:outdoor"}}),
        )],
    );
    let mut values = snapshot();
    values.sensors.insert(
        "outdoor".into(),
        Observation {
            value: Some(MessageArgument::Forms(MessageForms {
                text: "{message_macro_x}".into(),
                tts: "{message_macro_x}".into(),
                morse: "literal value".into(),
            })),
            observed_at_ms: Some(100),
            quality: ReadingQuality::Valid,
        },
    );
    let program = recipe.prepare(&catalog, &values).unwrap();
    assert_eq!(program.primary.len(), 3);
    assert_eq!(
        program.primary[1].speech.as_ref().unwrap().text,
        "Temperature is {message_macro_x}."
    );
    values.sensors.get_mut("outdoor").unwrap().quality = ReadingQuality::Stale;
    let stale = recipe.prepare(&catalog, &values).unwrap();
    assert_eq!(stale.primary[0], program.primary[0]);
    assert_eq!(stale.primary[2], program.primary[2]);
    assert_eq!(
        stale.primary[1].speech.as_ref().unwrap().text,
        "outdoor is unavailable."
    );
}

#[test]
fn composition_prepares_new_values_without_mutating_prior_attempt() {
    let (recipe, catalog) = registered_recipe(
        "{ site-time }",
        &[("site-time", json!({"bindings":{"time":"time"}}))],
    );
    let mut values = snapshot();
    let first = recipe.prepare(&catalog, &values).unwrap();
    values.civil = CivilTime::new(2026, 10, 18, Weekday::Sunday, 13, 26).unwrap();
    let second = recipe.prepare(&catalog, &values).unwrap();
    assert_eq!(
        first.primary[0].speech.as_ref().unwrap().text,
        "The time is \u{2067}one\u{2063}twenty-five\u{2063}PM\u{2069}."
    );
    assert_eq!(
        second.primary[0].speech.as_ref().unwrap().text,
        "The time is \u{2067}one\u{2063}twenty-six\u{2063}PM\u{2069}."
    );
    assert_eq!(first.morse[0].text, "1:25 PM");
}

#[test]
fn composition_literal_inherits_its_defining_macro_not_the_invoker() {
    let (recipe, catalog) = registered_recipe(
        "{ root }",
        &[
            (
                "root",
                json!({
                    "content":"Root { quiet }",
                    "speech":{"model":"root.onnx","level_db":-6},
                    "morse":{"level_db":-10}
                }),
            ),
            (
                "quiet",
                json!({
                    "content":"Quiet",
                    "speech":{"model":"quiet.onnx","level_db":-20},
                    "morse":{"level_db":-30}
                }),
            ),
        ],
    );
    let program = recipe.prepare(&catalog, &snapshot()).unwrap();
    let rendered = program
        .primary
        .iter()
        .map(|part| part.speech.as_ref().unwrap().model.as_os_str());
    assert!(recipe.speech_selectors().eq(rendered));
    assert_eq!(program.primary[0].speech.as_ref().unwrap().level_db, -6);
    assert_eq!(program.primary[1].speech.as_ref().unwrap().level_db, -20);
    assert_eq!(program.morse[0].level_db, -10);
    assert_eq!(program.morse[1].level_db, -30);
}

#[test]
fn composition_numeric_values_do_not_become_node_numbers() {
    let (recipe, catalog) = registered_recipe(
        "{ site-temperature }",
        &[(
            "site-temperature",
            json!({"bindings":{"temperature":"sensor:outdoor"}}),
        )],
    );
    let mut values = snapshot();
    values.sensors.insert(
        "outdoor".into(),
        Observation {
            value: Some(MessageArgument::Number(75.0)),
            observed_at_ms: Some(100),
            quality: ReadingQuality::Valid,
        },
    );
    let program = recipe.prepare(&catalog, &values).unwrap();
    assert_eq!(
        program.primary[0].speech.as_ref().unwrap().text,
        "Temperature is 75."
    );
    assert_eq!(program.morse[0].text, "TEMP 75");
}

#[test]
fn composition_civil_and_deadline_bindings_keep_their_own_context() {
    let catalog = english_catalog();
    let mut values = snapshot();
    for (source, expected) in [
        (BindingSource::DayOfWeek, "Sunday"),
        (BindingSource::LinkStatus, "No links"),
    ] {
        let BoundValue::Available(MessageArgument::Forms(forms)) =
            values.binding(&source, &catalog).unwrap()
        else {
            panic!("expected localized forms");
        };
        assert_eq!(forms.tts, expected);
    }
    for (hour, expected) in [
        (0, "Good Morning"),
        (12, "Good Afternoon"),
        (17, "Good Evening"),
    ] {
        values.civil = CivilTime::new(2026, 10, 18, Weekday::Sunday, hour, 0).unwrap();
        let BoundValue::Available(MessageArgument::Forms(forms)) =
            values.binding(&BindingSource::Greeting, &catalog).unwrap()
        else {
            panic!("expected greeting");
        };
        assert_eq!(forms.tts, expected);
    }
    assert_eq!(
        values.binding(&BindingSource::TimeRemaining, &catalog),
        Err(CompositionError::Preparation)
    );
    values.time_remaining = Some(MessageArgument::Number(60.0));
    assert_eq!(
        values.binding(&BindingSource::TimeRemaining, &catalog),
        Ok(BoundValue::Available(MessageArgument::Number(60.0)))
    );
    values.inputs.insert(
        "door".into(),
        Observation {
            value: Some(MessageArgument::Number(1.0)),
            observed_at_ms: Some(1),
            quality: ReadingQuality::Valid,
        },
    );
    assert_eq!(
        values.binding(&BindingSource::Input("door".into()), &catalog),
        Ok(BoundValue::Available(MessageArgument::Number(1.0)))
    );
}

#[test]
fn composition_media_and_attention_preserve_order_and_fallback() {
    let (recipe, catalog) = registered_recipe(
        "{ attention } { recording } { attention }",
        &[
            ("attention", json!({"tone":{"sequence":"1000/200"}})),
            ("recording", json!({"file":"id.wav","morse":{"text":"E"}})),
        ],
    );
    let program = recipe.prepare(&catalog, &snapshot()).unwrap();
    assert!(recipe.validate_catalog(&catalog).is_ok());
    assert_eq!(program.primary.len(), 3);
    assert!(program.primary[0].tone.is_some());
    assert_eq!(
        program.primary[1].file.as_deref(),
        Some(std::path::Path::new("id.wav"))
    );
    assert_eq!(program.primary[2], program.primary[0]);
    assert_eq!(program.morse.len(), 1);
    assert_eq!(program.morse[0].text, "E");
    assert_eq!(
        recipe.prepare_text(&catalog, &snapshot()),
        Err(CompositionError::Preparation)
    );
    let mut settings = recipe.settings_for(None).clone();
    settings.speech_defaults.voice.clear();
    let source = spoken_source(
        MessageForms {
            text: "ID".into(),
            tts: "ID".into(),
            morse: "ID".into(),
        },
        &settings,
    )
    .unwrap();
    assert!(source.speech.is_none());
    assert_eq!(source.morse.unwrap().text, "ID");
}

#[test]
fn composition_site_selectors_respect_command_size_and_report_active_input() {
    let catalog = english_catalog();
    use crate::config::resources::candidate::ResourceScope;
    use crate::station_fixture::{PORT, configuration};
    let domain = configuration(
        &[(PORT, "radio")],
        &[(PORT, ResourceKind::Input, "door", json!({"dtmf_id":"1"}))],
    );
    let recipes = MessageRecipes::modular(
        &domain.scopes[&ResourceScope::Port(PORT.parse().unwrap())],
        PORT,
    )
    .unwrap();
    assert!(recipes.site_selectors.contains_key("1"));
    let mut values = snapshot();
    values.inputs.insert(
        "door".into(),
        Observation {
            value: Some(MessageArgument::Number(1.0)),
            observed_at_ms: Some(1),
            quality: ReadingQuality::Valid,
        },
    );
    let program = recipes.items[recipes.site_selectors["1"]]
        .prepare(&catalog, &values)
        .unwrap();
    assert_eq!(
        program.primary[0].speech.as_ref().unwrap().text,
        "door is active."
    );
}

#[test]
fn flat_identity_arguments_use_the_immutable_peer_and_explicit_port() {
    use crate::config::IdentitySource::*;
    let catalog = MessageCatalog::from_sources("en-US", crate::messages::ENGLISH, None).unwrap();
    let mut observed = snapshot();
    observed.port.allstarlink_number = Some("987".into());
    observed.port.allstarlink_callsign = Some("K1ABC".into());
    observed.port.echolink_number = Some("567".into());
    observed.port.echolink_callsign = Some("K2ABC".into());
    observed.port.name = "Home".into();
    assert!(
        observed
            .binding(&BindingSource::Identity(PeerNumber), &catalog)
            .is_err()
    );
    observed.event = Some(MessageEventIdentity {
        kind: "connected".into(),
        peer_protocol: Some("echolink".into()),
        peer_number: Some("001".into()),
        peer_callsign: Some("K3ABC".into()),
    });
    for (source, expected, spoken) in [
        (NodeName, "Home", "Home"),
        (AllstarlinkNumber, "987", "9,8,7"),
        (AllstarlinkCallsign, "K1ABC", "K,1,A,B,C"),
        (EcholinkNumber, "567", "5,6,7"),
        (EcholinkCallsign, "K2ABC", "K,2,A,B,C"),
        (PeerNumber, "001", "0,0,1"),
        (PeerCallsign, "K3ABC", "K,3,A,B,C"),
        (PeerProtocol, "echolink", "echolink"),
        (EventKind, "connected", "connected"),
    ] {
        assert_eq!(
            observed
                .binding(&BindingSource::Identity(source), &catalog)
                .unwrap(),
            BoundValue::Available(MessageArgument::Forms(MessageForms {
                text: expected.into(),
                tts: spoken.into(),
                morse: expected.into()
            }))
        );
    }
    observed.event.as_mut().unwrap().peer_callsign = None;
    assert!(
        observed
            .binding(&BindingSource::Identity(PeerCallsign), &catalog)
            .is_err()
    );
}

#[test]
fn public_fluent_media_parts_use_one_attempt_and_never_dispatch_formatted_input() {
    use crate::composition::PublicMessageSource;
    use crate::messages::patterns::NativePattern;
    let base = recipe("Literal");
    let mut settings = base.settings_for(None).clone();
    settings
        .bindings
        .insert("observed".into(), BindingSource::Sensor("a/b".into()));
    let (catalog, _) = MessageCatalog::from_sources("en-US", crate::messages::ENGLISH, None)
        .unwrap()
        .project_locales(&"en-US".parse().unwrap(), &BTreeMap::new())
        .unwrap();
    let pattern = NativePattern::parse("Reading { $observed }").unwrap();
    let compiled = Composition::compile_public(
        settings.clone(),
        &PublicMessageSource::Content(pattern),
        Arc::new(BTreeMap::new()),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &catalog,
        MorseRequirement::Required,
    )
    .unwrap();
    let mut values = snapshot();
    values.sensors.insert(
        "a/b".into(),
        Observation {
            value: Some(uniform("{ file }")),
            observed_at_ms: Some(23),
            quality: ReadingQuality::Valid,
        },
    );
    let rendered = compiled.prepare_text(&catalog, &values).unwrap();
    assert_eq!(rendered[0].text, "Reading { file }");
    let program = compiled.prepare(&catalog, &values).unwrap();
    assert_eq!(program.primary.len(), 1);
    assert!(program.primary[0].file.is_none());
    values.sensors.get_mut("a/b").unwrap().quality = ReadingQuality::Stale;
    assert!(
        compiled.prepare_text(&catalog, &values).unwrap()[0]
            .text
            .contains("unavailable")
    );
    values.sensors.get_mut("a/b").unwrap().quality = ReadingQuality::Valid;
    values.sensors.get_mut("a/b").unwrap().value = Some(uniform(&"é".repeat(64)));
    assert!(compiled.prepare_text(&catalog, &values).is_err());
}

#[test]
fn review35_explicit_media_requires_valid_static_morse() {
    use crate::{
        composition::PublicMessageSource, media::MorseSource, messages::patterns::NativePattern,
    };
    let (catalog, _) = MessageCatalog::from_sources("en-US", crate::messages::ENGLISH, None)
        .unwrap()
        .project_locales(&"en-US".parse().unwrap(), &Default::default())
        .unwrap();
    let mut settings = recipe("Literal").settings_for(None).clone();
    settings.media.file = Some("recording.wav".into());
    settings.media.morse = Some(MorseSource {
        text: "你好".into(),
        speed_wpm: 20,
        frequency_hz: 800.0,
        level_db: -6,
    });
    let source = PublicMessageSource::Media {
        speech: None,
        morse: Some(NativePattern::parse("你好").unwrap()),
    };
    assert!(
        Composition::compile_public(
            settings,
            &source,
            Arc::new(BTreeMap::new()),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &catalog,
            MorseRequirement::Required
        )
        .is_err()
    );
}
#[test]
fn review35_captured_typed_and_ordinary_values_share_the_actual_format_call() {
    use crate::messages::{patterns::NativePattern, projection::LocalizedMessage};
    let mut projected = LocalizedMessage::default();
    projected
        .locales
        .entry("en-US".parse().unwrap())
        .or_default()
        .insert(
            "text".into(),
            NativePattern::parse("{ $greeting_text } / { $node-name }").unwrap(),
        );
    let (catalog, bindings) = MessageCatalog::from_sources("en-US", crate::messages::ENGLISH, None)
        .unwrap()
        .project_locales(
            &"en-US".parse().unwrap(),
            &BTreeMap::from([("time-announcement".into(), projected)]),
        )
        .unwrap();
    let mut settings = recipe("Literal").settings_for(None).clone();
    settings.message_id = Some("time-announcement".into());
    settings.bindings = bindings["time-announcement"].clone();
    let mut values = snapshot();
    values.port.name = "Station".into();
    values.capture_builtin(&Message::TimeAnnouncement {
        greeting_text: "Good day",
        greeting_tts: "Good day",
        time: "12:34",
    });
    assert_eq!(
        message_forms(&settings, &TextValues::Playback(&values, false), &catalog)
            .unwrap()
            .text,
        "Good day / Station"
    );
}

#[test]
fn real_argument_fallback_resolves_the_installed_forms_own_normal_binding() {
    use crate::messages::{patterns::NativePattern, projection::LocalizedMessage};
    let en = crate::messages::ENGLISH;
    let mut def = LocalizedMessage::default();
    def.locales
        .entry("fr".parse().unwrap())
        .or_default()
        .insert(
            "text".into(),
            NativePattern::parse("long { $node-name }").unwrap(),
        );
    let (catalog, bindings) =
        MessageCatalog::from_sources("fr", en, Some("no-links =\n    .text = PORT { $node-key }"))
            .unwrap()
            .project_locales(
                &"fr".parse().unwrap(),
                &BTreeMap::from([("no-links".into(), def)]),
            )
            .unwrap();
    let mut settings = recipe("Literal").settings_for(None).clone();
    settings.bindings = bindings["no-links"].clone();
    settings.message_id = Some("no-links".into());
    let mut at_playback = snapshot();
    let saved_node = std::mem::take(&mut at_playback.node);
    at_playback.port.name = "Ridge".into();
    assert_eq!(
        message_forms(
            &settings,
            &TextValues::Playback(&at_playback, false),
            &catalog
        )
        .unwrap()
        .text,
        "long Ridge"
    );
    at_playback.node = saved_node;
    at_playback.port.name = "z".repeat(126);
    let formatted = message_forms(
        &settings,
        &TextValues::Playback(&at_playback, false),
        &catalog,
    )
    .unwrap();
    assert_eq!(formatted.text, format!("PORT {}", at_playback.node));
}
#[test]
fn captured_link_count_remains_numeric_and_unitless_rig_settings_stay_silent() {
    let mut values = snapshot();
    values.capture_builtin(&Message::LinkStatus {
        count: 2,
        peer: "1000",
        mode: crate::messages::LinkDisplayMode::Monitor,
    });
    assert_eq!(
        values.builtin["link-status"]["count"],
        crate::messages::MessageArgument::Number(2.0)
    );
    let catalog = MessageCatalog::from_sources("en-US", crate::messages::ENGLISH, None).unwrap();
    for (units, expected) in [(0.0, ""), (4.0, "DB")] {
        let arguments = BTreeMap::from([(
            "units".into(),
            crate::messages::MessageArgument::Number(units),
        )]);
        let forms = catalog
            .format_named_scoped("remote-unit", &arguments, &Default::default())
            .unwrap();
        assert_eq!(forms.morse, expected);
    }
}

#[test]
fn sparse_builtin_presentation_retains_its_captured_arguments() {
    let (catalog, bindings) = MessageCatalog::from_sources("en-US", crate::messages::ENGLISH, None)
        .unwrap()
        .project_locales(
            &"en-US".parse().unwrap(),
            &BTreeMap::from([("time-announcement".into(), Default::default())]),
        )
        .unwrap();
    let mut settings = recipe("Literal").settings_for(None).clone();
    settings.message_id = Some("time-announcement".into());
    settings.bindings = bindings["time-announcement"].clone();
    let mut values = snapshot();
    values.capture_builtin(&Message::TimeAnnouncement {
        greeting_text: "Good day",
        greeting_tts: "Hello",
        time: "12:34",
    });
    assert_eq!(
        message_forms(&settings, &TextValues::Playback(&values, false), &catalog)
            .unwrap()
            .tts,
        "Hello. The time is 12:34."
    );
}

#[test]
fn round_two_media_native_reference_validates_english_and_uses_optional_morse_fallback() {
    use crate::{
        composition::PublicMessageSource,
        media::MorseSource,
        messages::{patterns::NativePattern, projection::LocalizedMessage},
    };
    for (en, fr, valid) in [("GO", "你好", true), ("你好", "GO", false)] {
        let mut label = LocalizedMessage::default();
        for (lang, text) in [("en-US", en), ("fr", fr)] {
            let forms = label.locales.entry(lang.parse().unwrap()).or_default();
            for (attr, source) in [("text", text), ("tts", "Okay"), ("morse", "OK")] {
                forms.insert(attr.into(), NativePattern::parse(source).unwrap());
            }
        }
        let localized = BTreeMap::from([("label".into(), label)]);
        let (catalog, _) = MessageCatalog::from_sources("en-US", crate::messages::ENGLISH, None)
            .unwrap()
            .project_locales(&"fr".parse().unwrap(), &localized)
            .unwrap();
        let mut settings = recipe("Literal").settings_for(None).clone();
        settings.media.file = Some("recording.wav".into());
        settings.media.morse = Some(MorseSource {
            text: "{ label.text }".into(),
            speed_wpm: 20,
            frequency_hz: 800.0,
            level_db: -6,
        });
        let pattern = NativePattern::parse("{ label.text }").unwrap();
        for payload in [
            PublicMessageSource::Media {
                speech: None,
                morse: Some(pattern.clone()),
            },
            PublicMessageSource::Content(pattern),
        ] {
            let result = Composition::compile_public(
                settings.clone(),
                &payload,
                Arc::new(BTreeMap::new()),
                &BTreeMap::new(),
                &localized,
                &catalog,
                MorseRequirement::Required,
            );
            assert_eq!(result.is_ok(), valid);
            if let Ok(recipe) = result {
                assert_eq!(
                    recipe.prepare(&catalog, &snapshot()).unwrap().morse[0].text,
                    "GO"
                );
            }
        }
    }
}
#[test]
fn round_two_site_fallback_keeps_its_alias_binding() {
    use crate::messages::{patterns::NativePattern, projection::LocalizedMessage};
    let mut site = LocalizedMessage::default();
    for (lang, attr, val) in [
        ("en-US", "text", "EN"),
        ("en-US", "tts", "SAY"),
        ("en-US", "morse", "EN"),
        ("fr", "text", "SITE { $alias }"),
    ] {
        site.locales
            .entry(lang.parse().unwrap())
            .or_default()
            .insert(attr.into(), NativePattern::parse(val).unwrap());
    }
    site.bindings.insert(
        "alias".into(),
        BindingSource::from_public_path("node.key").unwrap(),
    );
    let mut port = site.clone();
    port.bindings.insert(
        "alias".into(),
        BindingSource::from_public_path("node.name").unwrap(),
    );
    port.locales
        .get_mut(&"fr".parse().unwrap())
        .unwrap()
        .insert(
            "text".into(),
            NativePattern::parse("LONG { $alias }").unwrap(),
        );
    let previous = BTreeMap::from([("notice".into(), site)]);
    let current = BTreeMap::from([("notice".into(), port)]);
    let (catalog, bindings, _) =
        MessageCatalog::from_sources("en-US", crate::messages::ENGLISH, None)
            .unwrap()
            .project_message_sources(
                &"fr".parse().unwrap(),
                &current,
                &Default::default(),
                &previous,
            )
            .unwrap();
    let mut settings = recipe("Literal").settings_for(None).clone();
    settings.message_id = Some("notice".into());
    settings.bindings = bindings["notice"].clone();
    let mut values = snapshot();
    values.port.name = "Z".repeat(126);
    assert_eq!(
        message_forms(&settings, &TextValues::Playback(&values, false), &catalog)
            .unwrap()
            .text,
        format!("SITE {}", values.node)
    );
}

#[test]
fn port_name_keeps_its_spoken_form_when_morse_uses_the_site_fallback() {
    use crate::config::resources::candidate::ResourceScope;
    use crate::station_fixture::{PORT, SITE, configuration};

    for (name, expected_morse) in [("Ridge", "Ridge"), ("東京", "SITE")] {
        let domain = configuration(
            &[(PORT, "ridge")],
            &[
                (PORT, ResourceKind::Metadata, "", json!({"name":name})),
                (
                    SITE,
                    ResourceKind::Message,
                    "panel",
                    json!({"locales":{"en-US":{
                        "text":"Site display", "tts":"Site announcement", "morse":"SITE"
                    }}}),
                ),
                (
                    PORT,
                    ResourceKind::Message,
                    "panel",
                    json!({"locales":{"en-US":{
                        "text":"Panel { $node-name }", "tts":"Station { $node-name }", "morse":"{ $node-name }"
                    }}}),
                ),
            ],
        );
        let id = PORT.parse().unwrap();
        let messages = &domain.scopes[&ResourceScope::Port(id)].messages;
        let port = domain.protocols.port(id).unwrap();
        let values = MessageValueSnapshot {
            node: port.key.as_str().to_owned(),
            port: MessagePortIdentity::from(port),
            ..snapshot()
        };
        let recipe = &messages.recipes["panel"];
        let forms = recipe.prepare_text(&messages.catalog, &values).unwrap();
        assert_eq!(forms[0].text, format!("Panel {name}"));
        assert_eq!(forms[0].tts, format!("Station {name}"));
        assert_eq!(forms[0].morse, expected_morse);
        let program = recipe.prepare(&messages.catalog, &values).unwrap();
        assert_eq!(program.morse[0].text.trim(), expected_morse);
        assert!(
            program.primary[0]
                .speech
                .as_ref()
                .unwrap()
                .text
                .contains(name)
        );
    }
}

#[test]
fn round_three_site_candidate_localizes_unavailable_readings_only_when_selected() {
    use crate::messages::{patterns::NativePattern, projection::LocalizedMessage};
    for (path, input) in [("sensor:outdoor", false), ("input:outdoor", true)] {
        let mut site = LocalizedMessage::default();
        for (lang, attr, value) in [
            ("en-US", "text", "Ready"),
            ("en-US", "tts", "SAY"),
            ("en-US", "morse", "EN"),
            ("fr", "text", "TEMP { $reading }"),
        ] {
            site.locales
                .entry(lang.parse().unwrap())
                .or_default()
                .insert(attr.into(), NativePattern::parse(value).unwrap());
        }
        site.bindings.insert(
            "reading".into(),
            BindingSource::from_public_path(path).unwrap(),
        );
        let mut port = site.clone();
        port.locales
            .get_mut(&"fr".parse().unwrap())
            .unwrap()
            .insert(
                "text".into(),
                NativePattern::parse("LONG { $node-name }").unwrap(),
            );
        let previous = BTreeMap::from([("notice".into(), site)]);
        let current = BTreeMap::from([("notice".into(), port)]);
        let selected = "fr".parse().unwrap();
        let (catalog,bindings,_)=MessageCatalog::from_sources("fr",crate::messages::ENGLISH,Some("site-value-unavailable =\n    .text = { $label } indisponible\n    .tts = { $label } absent\n    .morse = { $label } ABSENT\n")).unwrap().project_message_sources(&selected,&current,&Default::default(),&previous).unwrap();
        let mut settings = recipe("Literal").settings_for(None).clone();
        settings.message_id = Some("notice".into());
        settings.bindings = bindings["notice"].clone();
        let mut values = snapshot();
        let readings = if input {
            &mut values.inputs
        } else {
            &mut values.sensors
        };
        readings.insert(
            "outdoor".into(),
            Observation {
                value: Some(MessageArgument::Number(7.0)),
                observed_at_ms: Some(15),
                quality: ReadingQuality::Stale,
            },
        );
        values.port.name = "AB".into();
        assert_eq!(
            message_forms(&settings, &TextValues::Playback(&values, false), &catalog)
                .unwrap()
                .text,
            "LONG AB"
        );
        values.port.name = "Z".repeat(126);
        let unavailable =
            message_forms(&settings, &TextValues::Playback(&values, false), &catalog).unwrap();
        assert_eq!(unavailable.text, "outdoor indisponible");
        assert_eq!(unavailable.tts, "outdoor absent");
        let readings = if input {
            &mut values.inputs
        } else {
            &mut values.sensors
        };
        readings.get_mut("outdoor").unwrap().quality = ReadingQuality::Valid;
        assert_eq!(
            message_forms(&settings, &TextValues::Playback(&values, false), &catalog)
                .unwrap()
                .text,
            "TEMP 7"
        );
    }
}

#[test]
fn scheduled_greeting_and_day_bindings_use_the_captured_civil_time_and_catalog() {
    let catalog = MessageCatalog::from_sources(
        "fr-CA",
        crate::messages::ENGLISH,
        Some("day-of-week =\n    .text = Vendredi\n    .tts = Vendredi\n    .morse = VENDREDI\n"),
    )
    .unwrap();
    let mut value = snapshot();
    for (hour, expected) in [
        (0, "Good Morning"),
        (12, "Good Afternoon"),
        (17, "Good Evening"),
    ] {
        value.civil = CivilTime::new(2026, 9, 18, Weekday::Friday, hour, 0).unwrap();
        for (binding, wanted) in [
            (BindingSource::Greeting, expected),
            (BindingSource::DayOfWeek, "Vendredi"),
        ] {
            let BoundValue::Available(MessageArgument::Forms(forms)) =
                value.binding(&binding, &catalog).unwrap()
            else {
                panic!("missing formatted binding")
            };
            assert_eq!(forms.text, wanted);
        }
    }
}

#[test]
fn site_queries_keep_their_selector_bounds_and_render_readings_in_the_selected_voice() {
    use crate::config::resources::candidate::ResourceScope;
    use crate::station_fixture::{PORT, configuration};

    let too_long = "9".repeat(128);
    let mut resources = vec![
        (PORT, ResourceKind::Input, "door", json!({"dtmf_id":"1"})),
        (
            PORT,
            ResourceKind::Input,
            "oversized",
            json!({"dtmf_id":too_long}),
        ),
        (
            PORT,
            ResourceKind::Sensor,
            "cabinet",
            json!({
                "label": "Cabinet", "dtmf_id": "2", "precision": 1, "unit": "celsius",
                "enabled": true, "source": {"type":"hwmon","device":"board","channel":"temp1_input"}
            }),
        ),
        (
            PORT,
            ResourceKind::Alarm,
            "heat",
            json!({
                "source": "cabinet", "condition": "above", "trip_value": 30,
                "clear_value": 29, "trip_message": "Cabinet is hot."
            }),
        ),
    ];
    let domain = configuration(&[(PORT, "ridge")], &resources);
    let scope = &domain.scopes[&ResourceScope::Port(PORT.parse().unwrap())];
    let recipes = MessageRecipes::modular(scope, "ridge").unwrap();
    assert_eq!(
        recipes
            .site_selectors
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["1", "2"]
    );
    assert_eq!(recipes.warnings.len(), 1);
    assert!(
        recipes
            .alarm_messages
            .contains_key(&("heat".into(), "trip_message"))
    );
    let input = &recipes.items[recipes.site_selectors["1"]];
    let meter = &recipes.items[recipes.site_selectors["2"]];
    assert!(input.playback().is_none());
    let mut values = snapshot();
    values.inputs.insert(
        "door".into(),
        Observation {
            quality: ReadingQuality::Valid,
            observed_at_ms: Some(10),
            value: Some(MessageArgument::Number(0.0)),
        },
    );
    values.sensors.insert(
        "cabinet".into(),
        Observation {
            quality: ReadingQuality::Valid,
            observed_at_ms: Some(11),
            value: Some(MessageArgument::Number(22.375)),
        },
    );
    let report = |recipe: &MessageRecipe, catalog: &MessageCatalog| {
        recipe.prepare(catalog, &values).unwrap().primary[0]
            .speech
            .as_ref()
            .unwrap()
            .text
            .clone()
    };
    let en = &scope.messages.catalog;
    assert_eq!(report(input, en), "door is inactive.");
    assert_eq!(
        report(&recipes.items[recipes.site_unavailable], en),
        "The requested site reading is unavailable."
    );
    assert_eq!(
        report(meter, en),
        "Cabinet is \u{2062}22.4\u{2069} degrees Celsius."
    );
    resources.push((PORT, ResourceKind::Metadata, "", json!({"language":"fr"})));
    let translated = crate::station_fixture::configuration_with_translation(
        &[(PORT, "ridge")],
        &resources,
        crate::messages::ENGLISH,
        Some("site-meter-report =\n    .tts = { $label } mesure { $value }{ $unit }.\n"),
    );
    let french = &translated.scopes[&ResourceScope::Port(PORT.parse().unwrap())];
    let localized = MessageRecipes::modular(french, "ridge").unwrap();
    let fr = &french.messages.catalog;
    assert_eq!(
        meter.prepare(fr, &values).err(),
        Some(CompositionError::Preparation)
    );
    assert_eq!(
        report(&localized.items[localized.site_selectors["2"]], fr),
        "Cabinet mesure \u{2066}22.4\u{2069} degrees Celsius."
    );
    values.inputs.clear();
    assert_eq!(
        input.prepare(en, &values).unwrap().primary[0]
            .speech
            .as_ref()
            .unwrap()
            .text,
        "door is unavailable."
    );
}

#[test]
fn message_admission_keeps_unique_selectors_and_preserves_oversized_recipes_by_index() {
    let make = || MessageRecipe::Composition(Box::new(recipe("Telemetry.")));
    let mut recipes = MessageRecipes::default();
    assert_eq!(
        recipes
            .register(make(), Some("1".repeat(127)), "station")
            .unwrap(),
        0
    );
    assert_eq!(
        recipes
            .register(make(), Some("1".repeat(128)), "station")
            .unwrap(),
        1
    );
    let [warning] = recipes.warnings.as_slice() else {
        panic!("the oversized selector should emit exactly one warning");
    };
    assert_eq!(
        (
            warning.line,
            warning.section.as_str(),
            warning.key.as_str(),
            warning.value.as_str(),
            warning.message.as_str(),
            warning.fallback.as_str(),
        ),
        (
            0,
            "station",
            "dtmf_id",
            "1".repeat(128).as_str(),
            "selector and effective prefix exceed the command length",
            "not DTMF addressable",
        )
    );
    assert_eq!(recipes.selectors.len(), 1);
    assert!(recipes.items[1].playback().is_some());
    assert!(
        recipes
            .register(make(), Some("1".repeat(127)), "station")
            .is_err()
    );
    assert_eq!(recipes.items.len(), 2);
}

#[test]
fn status_labels_use_the_current_equipment_clock_link_and_port_cut() {
    use crate::config::resources::candidate::ResourceScope;
    use crate::site::{SensorSnapshot, SiteSnapshot};
    use crate::station_fixture::{PORT, configuration};

    let domain = configuration(
        &[(PORT, "ridge")],
        &[
            (
                PORT,
                ResourceKind::Metadata,
                "",
                json!({"callsign":"K1RST"}),
            ),
            (
                PORT,
                ResourceKind::Message,
                "panel",
                json!({
                    "content": "Reading { $reading }, input { $input }. { $node-callsign } at { $time-with-seconds }: { $link-status }.",
                    "bindings": { "reading": "sensor:cabinet", "input": "input:door" }
                }),
            ),
        ],
    );
    let scope = &domain.scopes[&ResourceScope::Port(PORT.parse().unwrap())];
    let label = &scope.messages.recipes["panel"];
    let capture = snapshot();
    let clock = super::super::RuntimeClock {
        now_ms: 50,
        wall_seconds: 1_792_329_909,
        wall_subsecond_ms: 0,
        civil: Some((capture.civil, capture.civil_second)),
    };
    let mut site = SiteSnapshot {
        sensors: BTreeMap::from([(
            "cabinet".into(),
            SensorSnapshot {
                current: Observation {
                    value: Some(12.5),
                    observed_at_ms: Some(11),
                    quality: ReadingQuality::Valid,
                },
                smoothed: None,
                minimum: None,
                maximum: None,
            },
        )]),
        inputs: BTreeMap::from([(
            "door".into(),
            Observation {
                value: Some(true),
                observed_at_ms: Some(12),
                quality: ReadingQuality::Valid,
            },
        )]),
        ..SiteSnapshot::default()
    };
    let display = label
        .status_label(scope, &site, clock, Some("ridge"), None, || {
            Ok(forms("Linked"))
        })
        .unwrap();
    for expected in ["Reading 12.5, input 1.", "K1RST", ":25:09", "Linked"] {
        assert!(display.contains(expected), "{display}");
    }
    assert!(
        label
            .status_label(scope, &site, clock, Some("ridge"), None, || Err(
                CompositionError::Preparation
            ))
            .is_none()
    );
    assert!(
        label
            .status_label(
                scope,
                &site,
                super::super::RuntimeClock {
                    civil: None,
                    ..clock
                },
                Some("ridge"),
                None,
                || Ok(forms("Linked"))
            )
            .is_none()
    );
    site.inputs.get_mut("door").unwrap().quality = ReadingQuality::Stale;
    assert!(
        label
            .status_label(scope, &site, clock, Some("ridge"), None, || Ok(forms(
                "Linked"
            )))
            .is_none()
    );
    let status = TextValues::Status {
        site: &site,
        clock,
        scope,
        node_key: Some("ridge"),
        port: None,
        links: &|| Ok(forms("Linked")),
    };
    assert_eq!(
        status.binding(&BindingSource::TimeRemaining, &scope.messages.catalog),
        Err(CompositionError::Preparation)
    );
}

#[test]
fn localized_and_inline_clock_messages_prewarm_usable_configured_fragments() {
    use crate::config::resources::candidate::ResourceScope;
    use crate::station_fixture::{PORT, SITE, configuration};

    let domain = configuration(
        &[(PORT, "ridge")],
        &[
            (PORT, ResourceKind::Metadata, "", json!({"name":"Hilltop"})),
            (
                PORT,
                ResourceKind::TelemetrySettings,
                "",
                json!({"speech":{"voice":"station.onnx"}}),
            ),
            (
                PORT,
                ResourceKind::Message,
                "stable",
                json!({
                    "locales":{"en-US":{"text":"From { $node-name }.","tts":"From { $node-name }.","morse":"FROM RIDGE"}}
                }),
            ),
            (
                PORT,
                ResourceKind::Message,
                "clock",
                json!({
                    "locales":{"en-US":{"text":"From { $node-name } at { $time }.","tts":"From { $node-name } at { $time }.","morse":"TIME"}}
                }),
            ),
            (
                PORT,
                ResourceKind::Message,
                "inline-clock",
                json!({"content":"Time { $time }."}),
            ),
            (
                PORT,
                ResourceKind::Message,
                "media-clock",
                json!({
                    "speech":{"text":"Time { $time }."}, "morse":{"text":"TIME"}
                }),
            ),
            (
                PORT,
                ResourceKind::Message,
                "silent",
                json!({
                    "content":"Quiet configuration.", "speech":{"model":""}
                }),
            ),
            (
                PORT,
                ResourceKind::Message,
                "tone",
                json!({"tone":{"sequence":"500/10"}}),
            ),
            (
                PORT,
                ResourceKind::Message,
                "fixed-media",
                json!({
                    "speech":{"text":"Fixed announcement."}, "morse":{"text":"FIXED"}
                }),
            ),
            (
                SITE,
                ResourceKind::Message,
                "lower-clock",
                json!({
                    "locales":{"en-US":{"text":"Clock","tts":"At { $time }","morse":"TIME"}}
                }),
            ),
            (
                PORT,
                ResourceKind::Message,
                "lower-clock",
                json!({
                    "locales":{"en-US":{"text":"Ready","tts":"Ready","morse":"RDY"}}
                }),
            ),
            (
                PORT,
                ResourceKind::Message,
                "inherited-clock",
                json!({
                    "content":"Report { lower-clock.tts }."
                }),
            ),
            (
                PORT,
                ResourceKind::Message,
                "inherited-media-clock",
                json!({
                    "speech":{"text":"Report { lower-clock.tts }."}, "morse":{"text":"REPORT"}
                }),
            ),
        ],
    );
    let scope = &domain.scopes[&ResourceScope::Port(PORT.parse().unwrap())];
    for name in [
        "clock",
        "inline-clock",
        "media-clock",
        "inherited-clock",
        "inherited-media-clock",
    ] {
        assert!(scope.messages.recipes[name].uses_clock(), "{name}");
    }
    for name in ["stable", "silent", "tone", "fixed-media", "lower-clock"] {
        assert!(!scope.messages.recipes[name].uses_clock(), "{name}");
    }
    let text_only = scope
        .messages
        .compile_inline("{ stable }", MorseRequirement::TextOnly)
        .unwrap();
    let mut current = snapshot();
    current.port.name = "Hilltop".into();
    assert_eq!(
        text_only
            .prepare_text(&scope.messages.catalog, &current)
            .unwrap()[0]
            .text,
        "From Hilltop."
    );
    let prepared = domain.speech_prewarm();
    assert!(
        !prepared
            .iter()
            .any(|request| request.text.contains("Quiet configuration"))
    );
    for text in ["From \u{2066}Hilltop\u{2069}.", "\u{2066}Hilltop\u{2069}"] {
        assert!(
            prepared.iter().any(|request| {
                request.model == std::path::Path::new("station.onnx") && request.text == text
            }),
            "{text}"
        );
    }
    let port = domain.protocols.port(PORT.parse().unwrap()).unwrap();
    let identity = MessagePortIdentity::from(port);
    let configured = TextValues::Configured {
        node_key: port.key.as_str(),
        callsign: "",
        port: &identity,
    };
    for missing in [
        BindingSource::Sensor("cabinet".into()),
        BindingSource::LinkStatus,
        BindingSource::Callsign,
    ] {
        assert_eq!(
            configured.binding(&missing, &scope.messages.catalog),
            Err(CompositionError::Preparation)
        );
    }
}

#[test]
fn modular_admission_rejects_duplicate_selectors_in_an_assembled_scope() {
    use crate::config::resources::candidate::ResourceScope;
    use crate::station_fixture::{PORT, configuration};

    let mut domain = configuration(
        &[(PORT, "ridge")],
        &[(
            PORT,
            ResourceKind::Message,
            "first",
            json!({"content":"First.","dtmf_id":"1"}),
        )],
    );
    let domain = Arc::get_mut(&mut domain).unwrap();
    let scope = domain
        .scopes
        .get_mut(&ResourceScope::Port(PORT.parse().unwrap()))
        .unwrap();
    let messages = Arc::get_mut(&mut scope.messages).unwrap();
    let replacement = messages.recipes["first"].clone();
    messages.recipes.insert("replacement".into(), replacement);
    assert!(MessageRecipes::modular(scope, "ridge").is_err());
}

#[test]
fn media_rejects_a_morse_reference_missing_from_the_playback_catalog() {
    let (_, messages, _) = projected_telemetry(&[
        (
            ResourceKind::Message,
            "cue",
            json!({
                "locales":{"en-US":{"text":"Ready","tts":"Ready","morse":"READY"}}
            }),
        ),
        (
            ResourceKind::Message,
            "recording",
            json!({
                "file":"recording.wav", "morse":{"text":"{ cue.morse }"}
            }),
        ),
    ])
    .unwrap();
    let recording = &messages.recipes["recording"];
    assert_eq!(
        recording
            .prepare(&messages.catalog, &snapshot())
            .unwrap()
            .morse[0]
            .text,
        "READY"
    );
    let (_, other_catalog, _) = projected_telemetry(&[]).unwrap();
    assert_eq!(
        recording.prepare(&other_catalog.catalog, &snapshot()).err(),
        Some(CompositionError::Preparation)
    );
}

#[test]
fn station_identifier_has_one_spoken_callsign_and_one_morse_alternative() {
    let (recipe, catalog) = registered_recipe("{ $node-callsign }", &[]);
    assert_eq!(
        recipe.prepare(&english_catalog(), &snapshot()).err(),
        Some(CompositionError::Preparation)
    );
    for callsign in ["N0ACT", "K9ALT"] {
        let mut values = snapshot();
        values.callsign = callsign.to_owned();
        let p = recipe.prepare(&catalog, &values).unwrap();
        assert_eq!(p.primary.len(), 1);
        assert_eq!(
            p.primary[0]
                .speech
                .as_ref()
                .unwrap()
                .text
                .trim_matches(['\u{2066}', '\u{2069}']),
            spelled(callsign)
        );
        assert_eq!(p.morse.len(), 1);
        assert_eq!(p.morse[0].text.trim(), callsign);
    }
}
